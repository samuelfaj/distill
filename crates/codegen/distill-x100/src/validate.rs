// Modified for Distill by Samuel Fajreldines, 2026.
//! `100x validate`: the structural gate for the skill files (upstream
//! `lib/validate.mjs`, `lib/skill-spec.mjs`, `lib/skill-meta.mjs` and
//! `lib/validate-prose.mjs`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Value, json};

use crate::{CmdResult, Ctx, Fail, args, embedded};

pub const USAGE: &str = "
100x validate [--root <dir>] [--json] [--prose]

Structural gate for the skills. Each skill meets the Agent Skills specification (agentskills.io): the name is lowercase letters, digits and single hyphens and matches
its folder, the description fits 1024 characters, the only keys are name, description, license, compatibility (up to 500 characters), metadata (strings) and allowed-tools,
and the body stays under 5000 tokens. License, compatibility and metadata must match package.json (`node scripts/stamp-skills.mjs` writes them). The front matter must
parse as YAML. The house rules add: the description says when to use the skill, SKILL.md stays inside its line budget, no skill keeps a modes folder (a mode is a skill of its own),
links and referenced files exist, no skill names a file outside its own folder (another skill is named by its name, a shared guide is printed with `100x ref <name>`), every
file in references/ is named in SKILL.md and nothing in assets/ is orphaned, every `100x <command>` named in prose exists, and prose has no long dashes or placeholders.
--prose also runs unslop-text lint with the docs profile over skills, docs and the top level notes, and fails above a slop score of 8 per 1000 words.
It also compares the command lists in README.md and docs/design.md with the CLI, so they cannot drift.
It checks form, not meaning. A skill that tells the agent to force push or deploy to production still passes, so a person or the review reads what the instructions ask for.
It is skipped with a note when the pinned unslop-text is missing. Exit code 1 when anything fails.
";

const LONG_DASH: &str = r"[\u{2013}\u{2014}]";
const PLACEHOLDER: &str = r#"(?i)(?-u:\b)(TODO|FIXME|XXX|lorem ipsum)(?-u:\b)"#;
const PATH_MENTION: &str = r"(?:references|assets|templates|modes)/[A-Za-z0-9_./-]*[A-Za-z0-9_]\.(?:md|mjs|json|html|tsv|sh|css|js)";
const ESCAPING_MENTION: &str = r"\.\./[A-Za-z0-9_.-]+/\z";
const FLAGS: &str = r"(?:^|\s)(--[a-z][a-z0-9-]*)";
const FLAG_IN_USAGE: &str = r"--[a-z][a-z0-9-]*";

const PROSE_TARGETS: &[&str] = &["skills", "docs", "README.md", "NOTICE.md", "UPSTREAM.md"];
const PROSE_LIMIT: f64 = 8.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Finding {
    level: String,
    file: String,
    rule: String,
    message: String,
}

impl Finding {
    fn error(file: &str, rule: &str, message: impl Into<String>) -> Self {
        let file = if file.is_empty() { "." } else { file };
        Self {
            level: "error".to_owned(),
            file: file.to_owned(),
            rule: rule.to_owned(),
            message: message.into(),
        }
    }

    fn to_value(&self) -> Value {
        if self.rule == "prose-lint" {
            json!({
                "level": self.level,
                "rule": self.rule,
                "file": self.file,
                "message": self.message,
            })
        } else {
            json!({
                "level": self.level,
                "file": self.file,
                "rule": self.rule,
                "message": self.message,
            })
        }
    }
}

/// The files a validation reads: their paths relative to the root, with `/`, and
/// their text.
#[derive(Default)]
struct Repo {
    files: BTreeMap<String, String>,
    dirs: BTreeSet<String>,
    root: Option<PathBuf>,
}

impl Repo {
    fn embedded() -> Self {
        let mut repo = Self::default();
        repo.dirs.insert(String::new());
        for (name, bytes) in embedded::FILES {
            let text = String::from_utf8_lossy(bytes);
            repo.insert_file(name, &text);
        }
        repo
    }

    fn from_dir(root: &Path) -> Self {
        let mut repo = Self {
            root: Some(root.to_owned()),
            ..Self::default()
        };
        repo.dirs.insert(String::new());
        for folder in ["skills", "docs"] {
            let top = root.join(folder);
            if !top.is_dir() {
                continue;
            }
            repo.add_dir(folder);
            let mut stack = vec![(top, folder.to_owned())];
            while let Some((dir, rel)) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let path = format!("{rel}/{name}");
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    if kind.is_dir() {
                        repo.add_dir(&path);
                        stack.push((entry.path(), path));
                    } else {
                        let text = std::fs::read(entry.path())
                            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                            .unwrap_or_default();
                        repo.insert_file(&path, &text);
                    }
                }
            }
        }
        for file in ["package.json", "README.md", "NOTICE.md", "UPSTREAM.md"] {
            let path = root.join(file);
            if path.is_file() {
                let text = std::fs::read(&path)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                repo.insert_file(file, &text);
            }
        }
        repo
    }

    fn insert_file(&mut self, path: &str, text: &str) {
        for ancestor in ancestors(path) {
            self.dirs.insert(ancestor);
        }
        self.files.insert(path.to_owned(), text.to_owned());
    }

    fn add_dir(&mut self, path: &str) {
        for ancestor in ancestors(path) {
            self.dirs.insert(ancestor);
        }
        self.dirs.insert(path.to_owned());
    }

    fn text(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(String::as_str)
    }

    fn exists(&self, path: &str) -> bool {
        self.files.contains_key(path) || self.dirs.contains(path)
    }

    fn exists_on_disk(&self, dir: &str, path: &str) -> bool {
        self.root
            .as_ref()
            .is_some_and(|root| root.join(dir).join(path).exists())
    }

    fn is_dir(&self, path: &str) -> bool {
        self.dirs.contains(path)
    }

    /// Every file under `dir` that `keep` accepts, sorted by path.
    fn list_files(&self, dir: &str, keep: &dyn Fn(&str) -> bool) -> Vec<String> {
        if !self.exists(dir) {
            return Vec::new();
        }
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        self.files
            .keys()
            .filter(|path| path.starts_with(&prefix) && keep(path))
            .cloned()
            .collect()
    }

    /// The names of the folders directly under `dir`, sorted.
    fn child_dirs(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut names = BTreeSet::new();
        for path in &self.dirs {
            let Some(rest) = path.strip_prefix(&prefix) else {
                continue;
            };
            if let Some((name, _)) = rest.split_once('/') {
                names.insert(name.to_owned());
            } else if !rest.is_empty() {
                names.insert(rest.to_owned());
            }
        }
        names.into_iter().collect()
    }
}

fn ancestors(path: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut current = String::new();
    for part in path.split('/') {
        if part.is_empty() {
            continue;
        }
        if current.is_empty() {
            current.push_str(part);
        } else {
            current.push('/');
            current.push_str(part);
        }
        out.push(current.clone());
    }
    out
}

/// A path written relative to `base`, with `.` and `..` resolved.
fn resolve(base: &str, path: &str) -> String {
    let full = if path.starts_with('/') || base.is_empty() {
        path.to_owned()
    } else {
        format!("{base}/{path}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Whether `path`, read from `base`, is absolute or climbs above the repo root.
fn escapes_root(base: &str, path: &str) -> bool {
    if path.starts_with('/') {
        return true;
    }
    let mut depth = base.split('/').filter(|part| !part.is_empty()).count();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    false
}

fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn uniq(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

// The front matter of a SKILL.md as the Agent Skills specification allows it.

const SPEC_FIELDS: &[&str] = &[
    "name",
    "description",
    "license",
    "compatibility",
    "metadata",
    "allowed-tools",
];
const NAME_LIMIT: usize = 64;
const DESCRIPTION_LIMIT: usize = 1024;
const COMPATIBILITY_LIMIT: usize = 500;
const BODY_TOKEN_LIMIT: usize = 5000;
const BODY_LINE_LIMIT: usize = 500;
const NAME_SHAPE: &str = r"^(?:\p{L}|\p{N})+(?:-(?:\p{L}|\p{N})+)*$";
const NOT_A_STRING: &str = r"(?i)^(?:true|false|yes|no|on|off|null|~|[-+]?\d[\d_]*(?:\.\d*)?(?:[eE][-+]?\d+)?|0x[0-9a-f]+|0o[0-7]+|\.inf|\.nan)$";
const BLOCK_SCALARS: &[&str] = &[">", "|", ">-", "|-", ">+", "|+"];

struct Frontmatter {
    fields: Vec<(String, String)>,
    metadata: Option<Vec<(String, String)>>,
    problems: Vec<String>,
    body: String,
}

impl Frontmatter {
    fn field(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn metadata_value(&self, key: &str) -> Option<&str> {
        self.metadata
            .as_ref()?
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

fn put(entries: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some((_, old)) = entries.iter_mut().find(|(name, _)| name == key) {
        *old = value;
    } else {
        entries.push((key.to_owned(), value));
    }
}

struct Scalar {
    value: String,
    quoted: bool,
    problem: Option<String>,
}

fn scalar(key: &str, text: &str) -> Scalar {
    let value = text.trim();
    if value.starts_with('"') {
        if !regex(r#"^"(?:[^"\\]|\\.)*"$"#).is_match(value) {
            return Scalar {
                value: String::new(),
                quoted: true,
                problem: Some(format!(
                    "a double quoted {key} cannot hold an unescaped double quote"
                )),
            };
        }
        let parsed = serde_json::from_str::<String>(value)
            .unwrap_or_else(|_| value[1..value.len() - 1].to_owned());
        return Scalar {
            value: parsed,
            quoted: true,
            problem: None,
        };
    }
    if value.starts_with('\'') {
        if !regex(r"^'(?:[^']|'')*'$").is_match(value) {
            return Scalar {
                value: String::new(),
                quoted: true,
                problem: Some(format!(
                    "a single quoted {key} must double each apostrophe in it"
                )),
            };
        }
        return Scalar {
            value: value[1..value.len() - 1].replace("''", "'"),
            quoted: true,
            problem: None,
        };
    }
    if BLOCK_SCALARS.contains(&value) || value.is_empty() {
        return Scalar {
            value: value.to_owned(),
            quoted: false,
            problem: None,
        };
    }
    if regex(r":(\s|$)").is_match(value) {
        return Scalar {
            value: String::new(),
            quoted: false,
            problem: Some(format!(
                "a plain {key} cannot hold a colon and a space, YAML reads it as a new key. Put the {key} in double quotes"
            )),
        };
    }
    if regex(r"\s#").is_match(value) {
        return Scalar {
            value: String::new(),
            quoted: false,
            problem: Some(format!(
                "a plain {key} cannot hold a space and #, YAML reads it as a comment. Put the {key} in double quotes"
            )),
        };
    }
    if regex(r"^[\[\]{}&*!|>%@`,#]").is_match(value) {
        let first = value.chars().next().unwrap_or_default();
        return Scalar {
            value: String::new(),
            quoted: false,
            problem: Some(format!(
                "a plain {key} cannot start with {first}. Put the {key} in double quotes"
            )),
        };
    }
    Scalar {
        value: value.to_owned(),
        quoted: false,
        problem: None,
    }
}

fn parse_skill_frontmatter(text: &str) -> Option<Frontmatter> {
    let front = regex(r"(?s)^---\r?\n(.*?)\r?\n---[ \t]*(?:\r?\n|$)").captures(text)?;
    let raw = front.get(1)?.as_str();
    let body = text[front.get(0)?.end()..].to_owned();
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut problems = Vec::new();
    let mut metadata: Option<Vec<(String, String)>> = None;
    let mut in_metadata = false;
    let mut last: Option<String> = None;
    let top = regex(r"^([A-Za-z0-9_-]+):[ \t]*(.*)$");
    let nested_shape = regex(r"^[ \t]+([A-Za-z0-9_.-]+):[ \t]*(.*)$");
    for line in raw.split('\n').map(|line| line.trim_end_matches('\r')) {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if let Some(captures) = top.captures(line) {
            let key = &captures[1];
            let rest = &captures[2];
            if fields.iter().any(|(name, _)| name == key) {
                problems.push(format!("the key {key} is given twice"));
            }
            last = Some(key.to_owned());
            in_metadata = key == "metadata" && rest.trim().is_empty();
            if in_metadata {
                metadata = Some(Vec::new());
            } else if key == "metadata" {
                problems.push(
                    "metadata must be a block of key: value lines under \"metadata:\"".to_owned(),
                );
            }
            if key != "metadata" {
                let parsed = scalar(key, rest);
                if let Some(problem) = parsed.problem {
                    problems.push(problem);
                }
                put(&mut fields, key, parsed.value);
            } else {
                put(&mut fields, key, String::new());
            }
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            let trimmed: String = line.trim().chars().take(40).collect();
            problems.push(format!("the line \"{trimmed}\" is not a key: value pair"));
            continue;
        }
        if regex(r"^ *\t").is_match(line) {
            problems.push("tab characters must not be used in indentation, use spaces".to_owned());
            continue;
        }
        if in_metadata && let Some(captures) = nested_shape.captures(line) {
            let key = &captures[1];
            let parsed = scalar(&format!("metadata {key}"), &captures[2]);
            if let Some(problem) = parsed.problem {
                problems.push(problem);
            } else if parsed.value.is_empty() || BLOCK_SCALARS.contains(&parsed.value.as_str()) {
                problems.push(format!("metadata {key} must be a one line string"));
            } else if !parsed.quoted && regex(NOT_A_STRING).is_match(&parsed.value) {
                problems.push(format!(
                    "metadata {key} is {}, which YAML reads as a boolean or a number. Put it in double quotes, because metadata values are strings",
                    parsed.value
                ));
            }
            if let Some(entries) = metadata.as_ref()
                && entries.iter().any(|(name, _)| name == key)
            {
                problems.push(format!("metadata {key} is given twice"));
            }
            if let Some(entries) = metadata.as_mut() {
                put(entries, key, parsed.value);
            }
        } else if !last
            .as_deref()
            .and_then(|key| fields.iter().find(|(name, _)| name == key))
            .is_some_and(|(_, value)| BLOCK_SCALARS.contains(&value.as_str()))
        {
            let key = last.clone().unwrap_or_else(|| "null".to_owned());
            problems.push(format!(
                "{key} runs over more than one line. Keep each value on one line"
            ));
        }
    }
    Some(Frontmatter {
        fields,
        metadata,
        problems,
        body,
    })
}

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn estimate_tokens(text: &str) -> usize {
    js_len(text).div_ceil(4)
}

fn spec_findings(
    name: &str,
    text: &str,
    dir: &str,
    siblings: &[String],
    repo: &Repo,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let add = |out: &mut Vec<Finding>, rule: &str, message: String| {
        out.push(Finding::error(&format!("{dir}/SKILL.md"), rule, message));
    };
    let Some(front) = parse_skill_frontmatter(text) else {
        return out;
    };
    for problem in &front.problems {
        add(&mut out, "frontmatter-yaml", problem.clone());
    }
    if let Some(found) = front.field("name").filter(|name| !name.is_empty()) {
        if js_len(found) > NAME_LIMIT {
            add(
                &mut out,
                "spec-name",
                format!("name is {} characters, limit {NAME_LIMIT}", js_len(found)),
            );
        }
        if found != found.to_lowercase() || !regex(NAME_SHAPE).is_match(found) {
            add(
                &mut out,
                "spec-name",
                format!(
                    "name \"{found}\" must be lowercase letters, digits and single hyphens, with no hyphen at either end and no \"--\""
                ),
            );
        }
    }
    match front.field("name") {
        None | Some("") => add(&mut out, "spec-name", "name is required".to_owned()),
        Some(found) if found != name => add(
            &mut out,
            "name-matches-folder",
            format!("name \"{found}\" must equal folder \"{name}\""),
        ),
        Some(_) => {}
    }
    if let Some(license) = front.field("license")
        && license.trim().is_empty()
    {
        add(
            &mut out,
            "spec-license",
            "license is empty. Name a license or its file, or drop the key".to_owned(),
        );
    }
    if let Some(compatibility) = front.field("compatibility") {
        let length = js_len(compatibility);
        if !(1..=COMPATIBILITY_LIMIT).contains(&length) {
            add(
                &mut out,
                "spec-compatibility",
                format!(
                    "compatibility is {length} characters, it must be 1 to {COMPATIBILITY_LIMIT}"
                ),
            );
        }
    }
    if let Some(tools) = front.field("allowed-tools")
        && regex(r"[,\[\]]").is_match(tools)
    {
        add(
            &mut out,
            "spec-allowed-tools",
            "allowed-tools is one space separated string, such as \"Read Grep\", not a list"
                .to_owned(),
        );
    }
    if front.metadata.as_ref().is_some_and(Vec::is_empty) {
        add(
            &mut out,
            "spec-metadata",
            "metadata has no entries. Add key: value lines under it, or drop the key".to_owned(),
        );
    }
    for (key, _) in &front.fields {
        if !SPEC_FIELDS.contains(&key.as_str()) && key != "disable-model-invocation" {
            add(
                &mut out,
                "frontmatter-key",
                format!(
                    "unknown key \"{key}\". The spec allows {}. Anything else goes under metadata",
                    SPEC_FIELDS.join(", ")
                ),
            );
        }
    }
    let lines = text.split('\n').count();
    if lines > BODY_LINE_LIMIT {
        add(
            &mut out,
            "spec-body-lines",
            format!("{lines} lines, the spec asks for under {BODY_LINE_LIMIT}"),
        );
    }
    let tokens = estimate_tokens(&front.body);
    if tokens > BODY_TOKEN_LIMIT {
        add(
            &mut out,
            "spec-body-tokens",
            format!(
                "the body is about {tokens} tokens, the spec asks for under {BODY_TOKEN_LIMIT}. Move detail into references/"
            ),
        );
    }
    let sibling_path = regex(
        r"\.\./([A-Za-z0-9][A-Za-z0-9_.-]*)/(?:SKILL\.md|references/|assets/|[A-Za-z0-9_./-]+)",
    );
    let skill_named = regex(r"`(100x(?:-[a-z0-9]+)*)` skill(?-u:\b)");
    for file in repo.list_files(dir, &|path| path.ends_with(".md")) {
        let rel = file
            .strip_prefix(&format!("{dir}/"))
            .unwrap_or(&file)
            .to_owned();
        let content = repo.text(&file).unwrap_or_default();
        if !siblings.is_empty() {
            let named = uniq(
                skill_named
                    .captures_iter(content)
                    .map(|hit| hit[1].to_owned()),
            );
            for found in named {
                if !siblings.contains(&found) {
                    add(
                        &mut out,
                        "skill-unknown",
                        format!("{rel} names the `{found}` skill, and this repo has no such skill"),
                    );
                }
            }
        }
        let hits = uniq(
            sibling_path
                .find_iter(content)
                .map(|hit| hit.as_str().to_owned()),
        );
        for hit in hits {
            let parts: Vec<&str> = hit.split('/').collect();
            let first = parts.get(1).copied().unwrap_or("");
            let next = parts.get(2).copied().unwrap_or("");
            if siblings.iter().any(|sibling| sibling == first)
                || next == "SKILL.md"
                || next == "references"
                || next == "assets"
            {
                add(
                    &mut out,
                    "spec-escape",
                    format!(
                        "{rel} names {hit}, a file outside {name}. A skill reads only its own files. Name another skill by its name, or print a shared reference with `100x ref <name>`"
                    ),
                );
            }
        }
    }
    out
}

// The stamp every SKILL.md carries, from package.json (upstream `lib/skill-meta.mjs`).

const COMPATIBILITY: &str = "Needs the 100x command line tool on PATH (Node 22 or newer, and git) and the other skills of the 100x suite that this one names. The owner installs the tool from the pinned release named in docs/install.md of the repository, whose commands check its SHA-256 first, and the agent installs nothing. Browser checks use Playwright, which `100x browsers` installs.";

struct Stamp {
    license: String,
    compatibility: &'static str,
    metadata: Vec<(String, String)>,
}

fn repository_url(pkg: &Value) -> String {
    let raw = match pkg.get("repository") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(map)) => map
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    };
    let raw = raw.strip_prefix("git+").unwrap_or(&raw);
    raw.strip_suffix(".git").unwrap_or(raw).to_owned()
}

fn read_stamp(repo: &Repo) -> Result<Option<Stamp>, Fail> {
    let Some(text) = repo.text("package.json") else {
        return Ok(None);
    };
    let pkg: Value = serde_json::from_str(text).map_err(|error| Fail::new(error.to_string()))?;
    let repository = repository_url(&pkg);
    let license = pkg
        .get("license")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if license.is_empty() || repository.is_empty() {
        return Ok(None);
    }
    let owner = regex(r"github\.com/([^/]+)/")
        .captures(&repository)
        .map(|hit| hit[1].to_owned())
        .or_else(|| match pkg.get("author") {
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Object(map)) => map.get("name").and_then(Value::as_str).map(str::to_owned),
            _ => None,
        })
        .unwrap_or_else(|| "undefined".to_owned());
    let version = pkg
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("undefined")
        .to_owned();
    Ok(Some(Stamp {
        license,
        compatibility: COMPATIBILITY,
        metadata: vec![
            ("author".to_owned(), owner),
            ("version".to_owned(), version),
            ("repository".to_owned(), repository),
        ],
    }))
}

fn stamp_problems(text: &str, stamp: &Stamp) -> Vec<String> {
    let Some(front) = parse_skill_frontmatter(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let license = front.field("license").unwrap_or_default();
    if license != stamp.license {
        out.push(format!(
            "license is \"{license}\", package.json says \"{}\"",
            stamp.license
        ));
    }
    if front.field("compatibility") != Some(stamp.compatibility) {
        out.push("compatibility is missing or not the stamped sentence".to_owned());
    }
    for (key, value) in &stamp.metadata {
        if front.metadata_value(key) != Some(value.as_str()) {
            out.push(format!(
                "metadata {key} is \"{}\", it should be \"{value}\"",
                front.metadata_value(key).unwrap_or_default()
            ));
        }
    }
    out
}

// The command invocations a prose file names.

#[derive(Clone)]
struct Invocation {
    command: String,
    flags: Vec<String>,
}

fn flags_in(rest: &str) -> Vec<String> {
    let segment = regex(r"&&|\|\||[|;>]").split(rest).next().unwrap_or("");
    regex(FLAGS)
        .captures_iter(segment)
        .map(|hit| hit[1].to_owned())
        .collect()
}

fn command_invocations(text: &str) -> Vec<Invocation> {
    let mut found = Vec::new();
    let fenced = regex(r"(?ms)^```[^\n]*\n(.*?)^```");
    let fence_line = regex(r"^\s*(?:\$\s+)?(?:~/\.100x/bin/)?100x\s+([a-z][a-z-]*)(?-u:\b)(.*)$");
    for block in fenced.captures_iter(text) {
        for line in block[1].split('\n') {
            if let Some(hit) = fence_line.captures(line) {
                found.push(Invocation {
                    command: hit[1].to_owned(),
                    flags: flags_in(&hit[2]),
                });
            }
        }
    }
    let body = fenced.replace_all(text, "");
    let span = regex("`([^`\\n]+)`");
    let slash = regex(r"^/100x[\s-]");
    let hit_pattern = regex(r"(?:^|[\s/])100x\s+([a-z][a-z-]*)(?-u:\b)(.*)$");
    for span in span.captures_iter(&body) {
        let text = &span[1];
        if slash.is_match(text) {
            continue;
        }
        if let Some(hit) = hit_pattern.captures(text) {
            found.push(Invocation {
                command: hit[1].to_owned(),
                flags: flags_in(&hit[2]),
            });
        }
    }
    found
}

fn command_names() -> Vec<String> {
    crate::cli::COMMANDS
        .iter()
        .map(|command| command.name.to_owned())
        .collect()
}

fn command_usages() -> BTreeMap<String, String> {
    crate::cli::COMMANDS
        .iter()
        .filter(|command| !command.pass_through)
        .map(|command| (command.name.to_owned(), command.usage.to_owned()))
        .collect()
}

fn usage_flags(usage: &str) -> BTreeSet<String> {
    regex(FLAG_IN_USAGE)
        .find_iter(usage)
        .map(|hit| hit.as_str().to_owned())
        .collect()
}

fn validate_repo(repo: &Repo, check_invocations: bool) -> Result<Vec<Finding>, Fail> {
    let mut findings = Vec::new();
    let mut add = |file: &str, rule: &str, message: String| {
        findings.push(Finding::error(file, rule, message));
    };
    let commands = command_names();
    let usages = command_usages();
    let known: BTreeSet<&str> = commands
        .iter()
        .map(String::as_str)
        .chain(["help", "version"])
        .collect();
    let names = repo.child_dirs("skills");
    let stamp = read_stamp(repo)?;
    for name in &names {
        let dir = format!("skills/{name}");
        let skill_file = format!("{dir}/SKILL.md");
        let Some(text) = repo.text(&skill_file) else {
            add(&dir, "skill-file", "folder has no SKILL.md".to_owned());
            continue;
        };
        let Some(front) = parse_skill_frontmatter(text) else {
            add(
                &skill_file,
                "frontmatter",
                "missing frontmatter block".to_owned(),
            );
            continue;
        };
        let description = front.field("description").unwrap_or_default();
        for found in spec_findings(name, text, &dir, &names, repo) {
            add(&found.file, &found.rule, found.message);
        }
        if let Some(stamp) = &stamp {
            for problem in stamp_problems(text, stamp) {
                add(
                    &skill_file,
                    "skill-stamp",
                    format!("{problem}. Run `node scripts/stamp-skills.mjs`"),
                );
            }
        }
        if description.is_empty() || ["", ">", "|", ">-", "|-"].contains(&description) {
            add(
                &skill_file,
                "description",
                "description must be one line of plain text".to_owned(),
            );
        } else {
            if js_len(description) > DESCRIPTION_LIMIT {
                add(
                    &skill_file,
                    "description-length",
                    format!(
                        "{} characters, limit {DESCRIPTION_LIMIT}",
                        js_len(description)
                    ),
                );
            }
            if !regex(r"(?-u:\b)Use (when|for)(?-u:\b)").is_match(description) {
                add(
                    &skill_file,
                    "description-trigger",
                    "description needs \"Use when\" or \"Use for\" trigger words".to_owned(),
                );
            }
        }
        if front.field("disable-model-invocation") == Some("true") {
            add(
                &skill_file,
                "model-invocation",
                "A skill that sets disable-model-invocation cannot be called by the agent, so the modes could not call each other. Remove the key."
                    .to_owned(),
            );
        }
        let budget = if name == "100x" { 170 } else { 130 };
        let lines = text.split('\n').count();
        if lines > budget {
            add(
                &skill_file,
                "line-budget",
                format!("{lines} lines, budget {budget}. Move detail into references/."),
            );
        }

        let docs = repo.list_files(&dir, &|file| file.ends_with(".md"));
        let mention = regex(PATH_MENTION);
        let escaping = regex(ESCAPING_MENTION);
        let link = regex(r"\]\(([^)\s]+)\)");
        for file in &docs {
            let body = repo.text(file).unwrap_or_default();
            let mut hits = Vec::new();
            let mut at = 0usize;
            while let Some(hit) = mention.find(&body[at..]) {
                let start = at + hit.start();
                let end = at + hit.end();
                if escaping.is_match(&body[..start]) {
                    // The lookbehind blocks this hit; retry one byte in.
                    at = start + 1;
                } else {
                    hits.push(body[start..end].to_owned());
                    at = end;
                }
            }
            let mentions = uniq(hits);
            for found in mentions {
                let here = resolve(&dir, &found);
                let beside = resolve(dirname(file), &found);
                if !repo.exists(&here) && !repo.exists(&beside) {
                    add(file, "reference-missing", format!("{found} does not exist"));
                }
            }
            for hit in link.captures_iter(body) {
                let target = hit[1].split('#').next().unwrap_or("");
                if target.is_empty() || regex(r"(?i)^[a-z]+:").is_match(target) {
                    continue;
                }
                let beside = resolve(dirname(file), target);
                let here = resolve(&dir, target);
                let in_beside = !escapes_root(dirname(file), target) && repo.exists(&beside);
                let in_here = !escapes_root(&dir, target) && repo.exists(&here);
                if !in_beside
                    && !in_here
                    && !repo.exists_on_disk(dirname(file), target)
                    && !repo.exists_on_disk(&dir, target)
                {
                    add(
                        file,
                        "link-missing",
                        format!("link {} does not resolve", &hit[1]),
                    );
                }
            }
        }
        let modes = format!("{dir}/modes");
        if repo.exists(&modes) {
            add(
                &modes,
                "modes-folder",
                format!(
                    "{name} has a modes folder. A mode is a skill of its own, skills/<name>/SKILL.md, so the owner picks it by calling it and no word in a brief can"
                ),
            );
        }
        let points_to = |file: &str, rel: &str| {
            file != format!("{dir}/{rel}").as_str()
                && repo.text(file).is_some_and(|text| text.contains(rel))
        };
        for folder in ["references", "assets"] {
            let bundled = repo.list_files(&format!("{dir}/{folder}"), &|file| {
                folder == "assets" || file.ends_with(".md")
            });
            for file in bundled {
                let rel = file
                    .strip_prefix(&format!("{dir}/"))
                    .unwrap_or(&file)
                    .to_owned();
                if !docs.iter().any(|doc| points_to(doc, &rel)) {
                    add(
                        &file,
                        "reference-orphan",
                        format!("nothing in {name} points to {rel}"),
                    );
                } else if folder == "references" && !points_to(&skill_file, &rel) {
                    add(
                        &file,
                        "reference-depth",
                        format!(
                            "SKILL.md does not name {rel}, only another reference does. Name it in SKILL.md so it is one hop away"
                        ),
                    );
                }
            }
        }
    }

    if !commands.is_empty() {
        let mut compare = |file: &str, listed: &[String], where_: &str| {
            let missing: Vec<&String> = commands
                .iter()
                .filter(|name| !listed.contains(name))
                .collect();
            let extra: Vec<&String> = listed
                .iter()
                .filter(|name| !commands.contains(name))
                .collect();
            if !missing.is_empty() || !extra.is_empty() {
                let mut message = format!("{where_} is out of date with the CLI");
                if !missing.is_empty() {
                    message.push_str(&format!(
                        ". Missing {}",
                        missing
                            .iter()
                            .map(|name| name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                if !extra.is_empty() {
                    message.push_str(&format!(
                        ". Not commands {}",
                        extra
                            .iter()
                            .map(|name| name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                add(file, "command-list", message);
            }
        };
        if let Some(design) = repo.text("docs/design.md")
            && let Some(list) = regex(r"`100x ((?:[a-z][a-z-]*\|)+[a-z][a-z-]*)`").captures(design)
        {
            let listed: Vec<String> = list[1].split('|').map(str::to_owned).collect();
            compare("docs/design.md", &listed, "the command list");
        }
        if let Some(readme) = repo.text("README.md")
            && let Some(table) = regex(r"(?ms)^## The CLI\n(.*?)(?:^## |\z)").captures(readme)
        {
            let listed: Vec<String> = regex(r"(?m)^\|\s*`([a-z][a-z-]*)`\s*\|")
                .captures_iter(&table[1])
                .map(|hit| hit[1].to_owned())
                .collect();
            compare("README.md", &listed, "the CLI table");
        }
    }

    let mut prose = repo.list_files("skills", &|file| file.ends_with(".md"));
    prose.extend(repo.list_files("docs", &|file| file.ends_with(".md")));
    if repo.exists("README.md") {
        prose.push("README.md".to_owned());
    }
    let dash = regex(LONG_DASH);
    let placeholder = regex(PLACEHOLDER);
    for file in prose {
        let body = repo.text(&file).unwrap_or_default();
        for (index, line) in body.split('\n').enumerate() {
            if dash.is_match(line) {
                add(
                    &file,
                    "long-dash",
                    format!(
                        "line {} has a long dash. Use a period, comma or parentheses",
                        index + 1
                    ),
                );
            }
            if placeholder.is_match(line) {
                add(
                    &file,
                    "placeholder",
                    format!("line {} has a placeholder word", index + 1),
                );
            }
        }
        if check_invocations && known.len() > 2 {
            let mut seen = BTreeSet::new();
            for invocation in command_invocations(body) {
                if !known.contains(invocation.command.as_str()) {
                    if seen.insert(invocation.command.clone()) {
                        add(
                            &file,
                            "command-unknown",
                            format!("`100x {}` is not a command", invocation.command),
                        );
                    }
                    continue;
                }
                let allowed = usages
                    .get(&invocation.command)
                    .map(|usage| usage_flags(usage))
                    .unwrap_or_default();
                for flag in invocation.flags {
                    if !usages.contains_key(&invocation.command)
                        || ["--help", "--version"].contains(&flag.as_str())
                        || allowed.contains(&flag)
                        || seen.contains(&format!("{} {flag}", invocation.command))
                    {
                        continue;
                    }
                    seen.insert(format!("{} {flag}", invocation.command));
                    add(
                        &file,
                        "flag-unknown",
                        format!(
                            "`100x {}` has no {flag} flag. `100x help {}` lists them",
                            invocation.command, invocation.command
                        ),
                    );
                }
            }
        }
    }
    Ok(findings)
}

/// The skills this build embeds name only commands of this build. Copied from
/// `cli::validate_problems`, as a finding check.
fn embedded_command_findings() -> Vec<Finding> {
    let mut findings = Vec::new();
    for (skill, prefix) in embedded::skill_sources() {
        let path = format!("{prefix}SKILL.md");
        let Some(body) = embedded::text(&path) else {
            findings.push(Finding::error(&skill, "skill-file", "no SKILL.md"));
            continue;
        };
        if !body.contains(&format!("\nname: {skill}\n")) {
            findings.push(Finding::error(
                &skill,
                "name-matches-folder",
                "the name in SKILL.md is not the folder name",
            ));
        }
        if !body.contains("\ndescription:") {
            findings.push(Finding::error(&skill, "description", "no description"));
        }
    }
    let known: BTreeSet<&str> = crate::cli::COMMANDS
        .iter()
        .map(|command| command.name)
        .chain(["help"])
        .collect();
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
            if !word.is_empty() && !known.contains(word.as_str()) {
                findings.push(Finding::error(
                    name,
                    "command-unknown",
                    format!("`100x {word}` names no command"),
                ));
            }
        }
    }
    findings.sort_by(|one, two| {
        (&one.file, &one.rule, &one.message).cmp(&(&two.file, &two.rule, &two.message))
    });
    findings.dedup();
    findings
}

/// The `--prose` gate: the docs profile of `crate::text`, failing above a slop
/// score of [`PROSE_LIMIT`].
fn prose_lint(repo: &Repo) -> Vec<String> {
    let mut files = Vec::new();
    for target in PROSE_TARGETS {
        if !repo.exists(target) {
            continue;
        }
        if repo.is_dir(target) {
            files.extend(repo.list_files(target, &|file| file.ends_with(".md")));
        } else {
            files.push((*target).to_owned());
        }
    }
    files.sort();
    files.dedup();
    let mut output = Vec::new();
    for file in files {
        let source = repo.text(&file).unwrap_or_default();
        let score = crate::text::lint_source(
            source,
            &crate::text::LintOptions {
                profile: Some("docs".to_owned()),
                level: None,
                format: None,
                file: Some(file.clone()),
                ..Default::default()
            },
        )
        .map_or(0.0, |report| report.scores.slop.0);
        if score > PROSE_LIMIT {
            output.push(format!(
                "{file}: slop score {score}, above the limit of {PROSE_LIMIT}"
            ));
        }
    }
    output
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[("root", true), ("json", false), ("prose", false)],
        false,
    )?;
    let embedded_run = parsed.value("root").is_none();
    let repo = match parsed.value("root") {
        Some(root) => Repo::from_dir(Path::new(root)),
        None => Repo::embedded(),
    };
    let mut findings = validate_repo(&repo, !embedded_run)?;
    // The embedded set has no bin/, lib/, package.json, docs/ or plugin
    // manifests, so the checks that read them are skipped.
    if embedded_run {
        findings.extend(embedded_command_findings());
    }
    let prose = if parsed.flag("prose") {
        Some(prose_lint(&repo))
    } else {
        None
    };
    if let Some(problems) = &prose
        && !problems.is_empty()
    {
        findings.push(Finding::error(
            ".",
            "prose-lint",
            format!("unslop-text lint failed.\n{}", problems.join("\n")),
        ));
    }
    if parsed.flag("json") {
        let values: Vec<Value> = findings.iter().map(Finding::to_value).collect();
        let text =
            serde_json::to_string_pretty(&values).map_err(|error| Fail::new(error.to_string()))?;
        ctx.say(text);
    } else if findings.is_empty() {
        ctx.say(if prose.is_some() {
            "validate ok. prose lint ok"
        } else {
            "validate ok"
        });
    } else {
        for finding in &findings {
            ctx.say(format!(
                "{} {} {}: {}",
                finding.level, finding.rule, finding.file, finding.message
            ));
        }
    }
    Ok(i32::from(
        findings.iter().any(|finding| finding.level == "error"),
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    const GOOD: &str = "---\nname: 100x-demo\ndescription: Demo stage. Use when testing the validator with a sample skill.\n---\n# Demo\n\nRead references/a.md before starting. Run `100x doctor` to check the install.\n";

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, text).expect("write");
    }

    #[test]
    fn a_root_scan_reads_only_the_paths_validation_uses() {
        let box_ = tempfile::tempdir().expect("dir");
        let root = box_.path().join("repo");
        write(&root, "skills/100x-demo/SKILL.md", GOOD);
        write(&root, "docs/design.md", "design");
        write(&root, "README.md", "# readme");
        write(&root, "package.json", "{}");
        write(&root, "NOTICE.md", "notice");
        write(&root, "UPSTREAM.md", "upstream");
        write(&root, "target/debug/build.log", "big");
        write(&root, "node_modules/pkg/index.js", "js");

        let repo = Repo::from_dir(&root);

        assert!(repo.exists("skills"));
        assert!(repo.exists("skills/100x-demo/SKILL.md"));
        assert_eq!(repo.text("docs/design.md"), Some("design"));
        assert_eq!(repo.text("README.md"), Some("# readme"));
        assert_eq!(repo.text("package.json"), Some("{}"));
        assert_eq!(repo.text("NOTICE.md"), Some("notice"));
        assert_eq!(repo.text("UPSTREAM.md"), Some("upstream"));
        assert!(!repo.exists("target"));
        assert!(!repo.exists("node_modules"));
    }

    #[test]
    fn links_outside_the_repo_are_checked_on_disk() {
        let box_ = tempfile::tempdir().expect("dir");
        let absolute = format!("{GOOD}\nSee [ref](/skills/100x-demo/references/a.md).\n");
        let root = repository(&box_, Some(&absolute), None, &[]);
        assert!(rules(&root).contains(&"link-missing".to_owned()));

        let box_ = tempfile::tempdir().expect("dir");
        let climbing = format!("{GOOD}\nSee [docs](../../../docs/design.md).\n");
        let root = repository(
            &box_,
            Some(&climbing),
            None,
            &[("docs/design.md", "# Design\n")],
        );
        assert!(rules(&root).contains(&"link-missing".to_owned()));
    }

    fn repository(
        box_: &tempfile::TempDir,
        skill: Option<&str>,
        reference: Option<&str>,
        extra: &[(&str, &str)],
    ) -> PathBuf {
        let root = box_.path().join("repo");
        write(&root, "skills/100x-demo/SKILL.md", skill.unwrap_or(GOOD));
        write(
            &root,
            "skills/100x-demo/references/a.md",
            reference.unwrap_or("# A\n\nBody.\n"),
        );
        for (file, text) in extra {
            write(&root, file, text);
        }
        root
    }

    fn rules(root: &Path) -> Vec<String> {
        let repo = Repo::from_dir(root);
        validate_repo(&repo, true)
            .expect("validates")
            .into_iter()
            .map(|finding| finding.rule)
            .collect()
    }

    fn named_rules(root: &Path) -> Vec<String> {
        let repo = Repo::from_dir(root);
        validate_repo(&repo, true)
            .expect("validates")
            .into_iter()
            .map(|finding| format!("{} {}", finding.rule, finding.file))
            .collect()
    }

    fn spec_rules(text: &str, siblings: &[&str]) -> Vec<String> {
        let box_ = tempfile::tempdir().expect("tempdir");
        let dir = box_.path().join("skills/100x-demo");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("SKILL.md"), text).expect("write");
        let repo = Repo::from_dir(box_.path());
        spec_findings(
            "100x-demo",
            text,
            "skills/100x-demo",
            &siblings
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
            &repo,
        )
        .into_iter()
        .map(|finding| finding.rule)
        .collect()
    }

    #[test]
    fn a_clean_skill_passes() {
        let box_ = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            rules(&repository(&box_, None, None, &[])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_name_that_does_not_match_its_folder_fails() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&GOOD.replace("name: 100x-demo", "name: other")),
            None,
            &[],
        );
        assert_eq!(rules(&root), vec!["name-matches-folder"]);
    }

    #[test]
    fn a_description_without_trigger_words_or_over_the_limit_fails() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&GOOD.replace("Use when testing", "Handy for testing")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"description-trigger".to_owned()));
        let box_ = tempfile::tempdir().expect("tempdir");
        let long = GOOD.replace("sample skill.", &format!("{}.", "x".repeat(1100)));
        let root = repository(&box_, Some(&long), None, &[]);
        assert!(rules(&root).contains(&"description-length".to_owned()));
    }

    #[test]
    fn a_description_a_yaml_parser_rejects_fails_and_a_quoted_one_passes() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let plain = "description: Demo stage. Use when testing the validator with a sample skill.";
        for bad in [
            "description: Demo stage. Use when you pick the mode: mockup or report.",
            "description: Demo stage. Use when testing #1 of the validator.",
            "description: [Demo] Use when testing the validator.",
            "description: \"Demo stage. Use when a \"quoted\" word is in it.\"",
            "description: 'Demo stage. Use when it's wrong.'",
        ] {
            let root = repository(&box_, Some(&GOOD.replace(plain, bad)), None, &[]);
            assert!(
                rules(&root).contains(&"frontmatter-yaml".to_owned()),
                "{bad}"
            );
        }
        for good in [
            "description: \"Demo stage. Use when you pick the mode: mockup or report.\"",
            "description: 'Demo stage. Use when it''s fine: really.'",
            "description: \"Demo stage. Use when a \\\"quoted\\\" word is in it.\"",
        ] {
            let box_ = tempfile::tempdir().expect("tempdir");
            let root = repository(&box_, Some(&GOOD.replace(plain, good)), None, &[]);
            assert_eq!(rules(&root), Vec::<String>::new(), "{good}");
        }
    }

    #[test]
    fn a_modes_folder_and_a_path_into_a_sibling_skill_fail_but_a_skill_named_by_its_name_passes() {
        let other = "---\nname: 100x-other\ndescription: Other mode. Use when testing a pointer between skills.\n---\n# Other\n";
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            None,
            None,
            &[("skills/100x-demo/modes/lonely.md", "# Lonely\n")],
        );
        assert!(rules(&root).contains(&"modes-folder".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nThe other mode is the `100x-other` skill.\n"
            )),
            None,
            &[("skills/100x-other/SKILL.md", other)],
        );
        assert_eq!(rules(&root), Vec::<String>::new());

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nThe other mode is ../100x-other/SKILL.md.\n"
            )),
            None,
            &[("skills/100x-other/SKILL.md", other)],
        );
        assert_eq!(rules(&root), vec!["spec-escape"]);

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nThe other mode is ../100x-ghost/SKILL.md.\n"
            )),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"spec-escape".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nThe other mode is the `100x-ghost` skill.\n"
            )),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"skill-unknown".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nThe status mode is modes/status.md.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"reference-missing".to_owned()));
    }

    #[test]
    fn disable_model_invocation_and_a_long_skill_file_fail() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&GOOD.replace("---\n# Demo", "disable-model-invocation: true\n---\n# Demo")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"model-invocation".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}{}", "line\n".repeat(140))),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"line-budget".to_owned()));
    }

    #[test]
    fn a_missing_reference_an_orphan_reference_and_a_broken_link_fail() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nAlso read references/ghost.md.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"reference-missing".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            None,
            None,
            &[("skills/100x-demo/references/lonely.md", "# Lonely\n")],
        );
        assert!(rules(&root).contains(&"reference-orphan".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nSee [x](references/nope.md).\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"link-missing".to_owned()));
    }

    #[test]
    fn a_path_mention_inside_a_parent_path_still_reports_its_inner_path() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nRead ../x/references/assets/y.md.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"reference-missing".to_owned()));
    }

    #[test]
    fn a_plain_value_with_a_yaml_problem_is_dropped() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&GOOD.replace(
                "Demo stage. Use when testing the validator with a sample skill.",
                "Demo. Use when you pick the mode: mockup or report.",
            )),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"description".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&GOOD.replace("name: 100x-demo", "name: a: b")),
            None,
            &[],
        );
        let found = rules(&root);
        assert!(found.contains(&"spec-name".to_owned()));
        assert!(!found.contains(&"name-matches-folder".to_owned()));
    }

    #[test]
    fn a_link_to_a_file_beside_the_root_resolves_on_disk() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nSee [license](../../LICENSE).\n")),
            None,
            &[("LICENSE", "MIT\n")],
        );
        assert!(!rules(&root).contains(&"link-missing".to_owned()));
    }

    #[test]
    fn a_command_or_flag_the_cli_does_not_have_fails_in_spans_and_code_blocks() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nRun `100x frobnicate now`.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"command-unknown".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\n```\n~/.100x/bin/100x frobnicate\n```\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"command-unknown".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nRun `100x doctor --frobnicate`.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"flag-unknown".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\n```\n100x shots index.html --label x --bogus\n```\n"
            )),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"flag-unknown".to_owned()));
    }

    #[test]
    fn real_flags_pass_and_flags_after_and_belong_to_another_command() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nRun `100x shots index.html --label review --matrix phone` then `100x config set review.model x --global`.\n"
            )),
            None,
            &[],
        );
        assert_eq!(rules(&root), Vec::<String>::new());

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nRun `100x shots x --label a && git commit --message b`.\n"
            )),
            None,
            &[],
        );
        assert_eq!(rules(&root), Vec::<String>::new());
    }

    #[test]
    fn the_typed_token_and_sibling_skill_names_are_not_commands() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!(
                "{GOOD}\nType `$100x variants 3` or use `100x-setup` and the 100x skill.\n"
            )),
            None,
            &[],
        );
        assert_eq!(rules(&root), Vec::<String>::new());
    }

    #[test]
    fn long_dashes_and_placeholder_words_fail_in_prose() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let dash = char::from_u32(0x2014).expect("dash");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nA thing {dash} another thing.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"long-dash".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\nTODO finish this.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"placeholder".to_owned()));

        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&format!("{GOOD}\ntodo finish this.\n")),
            None,
            &[],
        );
        assert!(rules(&root).contains(&"placeholder".to_owned()));
    }

    #[test]
    fn the_command_lists_in_the_docs_must_match_the_cli() {
        let all = command_names();
        let table = |names: &[String]| {
            format!(
                "## The CLI\n\n| Command | Does |\n|---|---|\n{}\n\n## Credits\n",
                names
                    .iter()
                    .map(|name| format!("| `{name}` | does it. |"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let box_ = tempfile::tempdir().expect("tempdir");
        let ok = repository(
            &box_,
            None,
            None,
            &[
                (
                    "docs/design.md",
                    &format!("The commands are `100x {}`.\n", all.join("|")),
                ),
                ("README.md", &table(&all)),
            ],
        );
        assert_eq!(rules(&ok), Vec::<String>::new());

        let stale_names: Vec<String> = all
            .iter()
            .filter(|name| *name != "install" && *name != "run")
            .cloned()
            .collect();
        let readme_names: Vec<String> =
            all.iter().filter(|name| *name != "port").cloned().collect();
        let box_ = tempfile::tempdir().expect("tempdir");
        let stale = repository(
            &box_,
            None,
            None,
            &[
                (
                    "docs/design.md",
                    &format!(
                        "The commands are `100x {}|retired`.\n",
                        stale_names.join("|")
                    ),
                ),
                ("README.md", &table(&readme_names)),
            ],
        );
        let repo = Repo::from_dir(&stale);
        let findings: Vec<Finding> = validate_repo(&repo, true)
            .expect("validates")
            .into_iter()
            .filter(|finding| finding.rule == "command-list")
            .collect();
        assert_eq!(findings.len(), 2);
        assert!(findings[0]
            .message
            .contains("the command list is out of date with the CLI. Missing install, run. Not commands retired"));
        assert!(
            findings[1]
                .message
                .contains("the CLI table is out of date with the CLI. Missing port")
        );
    }

    #[test]
    fn frontmatter_keys_named_like_object_members_are_their_own_keys() {
        for key in ["constructor", "toString", "hasOwnProperty", "__proto__"] {
            let parsed = parse_skill_frontmatter(&format!(
                "---\nname: 100x-demo\ndescription: Demo.\n{key}: x\n---\n"
            ))
            .expect("frontmatter");
            assert!(
                !parsed
                    .problems
                    .iter()
                    .any(|problem| problem.contains("given twice")),
                "{key} is not given twice"
            );
            assert_eq!(parsed.field(key), Some("x"));
        }
        let parsed = parse_skill_frontmatter(
            "---\nname: 100x-demo\ndescription: Demo.\nmetadata:\n  constructor: \"a\"\n  __proto__: \"b\"\n---\n",
        )
        .expect("frontmatter");
        assert!(parsed.problems.is_empty());
        let metadata = parsed.metadata.expect("metadata");
        assert_eq!(metadata[0], ("constructor".to_owned(), "a".to_owned()));
        assert_eq!(metadata[1], ("__proto__".to_owned(), "b".to_owned()));
    }

    #[test]
    fn the_frontmatter_parser_reads_metadata_and_names_yaml_problems() {
        let good = parse_skill_frontmatter(
            "---\nname: 100x-demo\ndescription: Demo.\nlicense: MIT\nmetadata:\n  author: \"me\"\n  version: \"0.1.0\"\n---\n",
        )
        .expect("frontmatter");
        assert_eq!(good.field("license"), Some("MIT"));
        assert_eq!(good.metadata_value("author"), Some("me"));
        assert!(good.problems.is_empty());

        for (text, problem) in [
            (
                "metadata:\n  version: 1.0\n",
                "version is 1.0, which YAML reads as a boolean or a number. Put it in double quotes",
            ),
            ("metadata:\n  ready: yes\n", "ready is yes"),
            (
                "metadata: {a: b}\n",
                "metadata must be a block of key: value lines",
            ),
            (
                "license: MIT\nlicense: Apache-2.0\n",
                "license is given twice",
            ),
            (
                "compatibility: needs: node\n",
                "a plain compatibility cannot hold a colon and a space",
            ),
            (
                "license: MIT\n  and more\n",
                "license runs over more than one line",
            ),
        ] {
            let parsed = parse_skill_frontmatter(&format!(
                "---\nname: 100x-demo\ndescription: Demo.\n{text}---\n"
            ))
            .expect("frontmatter");
            assert!(
                parsed.problems.iter().any(|found| found.contains(problem)),
                "{text}: {:?}",
                parsed.problems
            );
        }
        assert!(parse_skill_frontmatter("# no front matter\n").is_none());
    }

    #[test]
    fn the_name_is_lowercase_digits_and_single_hyphens_and_matches_the_folder() {
        let named = |name: &str| {
            spec_rules(
                &format!("---\nname: {name}\ndescription: Demo.\n---\n"),
                &[],
            )
        };
        assert!(named("100x-demo").is_empty());
        for bad in ["Demo", "-demo", "demo-", "de--mo", "de_mo", "de mo"] {
            assert!(named(bad).contains(&"spec-name".to_owned()), "{bad} fails");
        }
        assert!(named(&"x".repeat(65)).contains(&"spec-name".to_owned()));
        assert!(named("other").contains(&"name-matches-folder".to_owned()));
        assert!(
            spec_rules("---\ndescription: Demo.\n---\n", &[]).contains(&"spec-name".to_owned())
        );
    }

    #[test]
    fn license_compatibility_metadata_and_allowed_tools_follow_the_spec() {
        let rules = |front: &str| {
            spec_rules(
                &format!("---\nname: 100x-demo\ndescription: Demo.\n{front}---\n# Demo\n"),
                &[],
            )
        };
        assert!(rules(
            "license: MIT\ncompatibility: \"Needs git.\"\nmetadata:\n  author: \"me\"\nallowed-tools: Read Grep\n"
        )
        .is_empty());
        assert!(rules("license: \"\"\n").contains(&"spec-license".to_owned()));
        assert!(
            rules(&format!("compatibility: \"{}\"\n", "x".repeat(501)))
                .contains(&"spec-compatibility".to_owned())
        );
        assert!(rules("compatibility: \"\"\n").contains(&"spec-compatibility".to_owned()));
        assert!(rules("allowed-tools: Read, Grep\n").contains(&"spec-allowed-tools".to_owned()));
        assert!(rules("allowed-tools: [Read, Grep]\n").contains(&"frontmatter-yaml".to_owned()));
        assert!(rules("metadata:\n").contains(&"spec-metadata".to_owned()));
        assert!(rules("metadata:\n  version: 2\n").contains(&"frontmatter-yaml".to_owned()));
        assert!(rules("argument-hint: \"[brief]\"\n").contains(&"frontmatter-key".to_owned()));
    }

    #[test]
    fn a_body_over_the_token_or_line_limit_fails() {
        assert!(
            spec_rules(
                &format!(
                    "---\nname: 100x-demo\ndescription: Demo.\n---\n{}",
                    "word ".repeat(4200)
                ),
                &[]
            )
            .contains(&"spec-body-tokens".to_owned())
        );
        assert!(
            spec_rules(
                &format!(
                    "---\nname: 100x-demo\ndescription: Demo.\n---\n{}",
                    "a\n".repeat(501)
                ),
                &[]
            )
            .contains(&"spec-body-lines".to_owned())
        );
    }

    #[test]
    fn a_sibling_file_path_fails_but_a_shell_path_that_only_starts_with_parent_does_not() {
        let siblings = ["100x-demo", "100x-other", "100x"];
        let body = |line: &str| {
            format!("---\nname: 100x-demo\ndescription: Demo.\n---\n# Demo\n\n{line}\n")
        };
        assert!(
            spec_rules(&body("Read ../100x/references/words.md first."), &siblings)
                .contains(&"spec-escape".to_owned())
        );
        assert!(
            spec_rules(&body("Follow ../100x-other/SKILL.md."), &siblings)
                .contains(&"spec-escape".to_owned())
        );
        assert!(
            spec_rules(&body("Read ../100x-other/notes.txt."), &siblings)
                .contains(&"spec-escape".to_owned())
        );
        assert!(
            spec_rules(
                &body("Run `git worktree add --detach ../wrapup-check`."),
                &siblings
            )
            .is_empty()
        );
        assert!(
            spec_rules(
                &body("Follow the `100x-other` skill, and print the guide with `100x ref words`."),
                &siblings
            )
            .is_empty()
        );
    }

    #[test]
    fn a_reference_only_another_reference_names_is_two_hops_and_an_asset_nothing_names_is_orphaned()
    {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = box_.path().join("repo");
        write(
            &root,
            "skills/100x-demo/SKILL.md",
            "---\nname: 100x-demo\ndescription: Demo. Use when testing.\n---\n# Demo\n\nRead references/a.md. Run `node assets/check.mjs`.\n",
        );
        write(
            &root,
            "skills/100x-demo/references/a.md",
            "# A\n\nThen read references/b.md.\n",
        );
        write(&root, "skills/100x-demo/references/b.md", "# B\n");
        write(&root, "skills/100x-demo/assets/check.mjs", "// check\n");
        write(&root, "skills/100x-demo/assets/unused.mjs", "// unused\n");
        assert_eq!(
            named_rules(&root),
            vec![
                "reference-depth skills/100x-demo/references/b.md".to_owned(),
                "reference-orphan skills/100x-demo/assets/unused.mjs".to_owned(),
            ]
        );
    }

    #[test]
    fn the_stamp_comes_from_package_json_and_a_drifting_skill_fails() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = box_.path().join("repo");
        write(
            &root,
            "package.json",
            r#"{"name":"x","version":"2.0.1","license":"MIT","repository":{"type":"git","url":"git+https://github.com/Acme/tools.git"}}"#,
        );
        write(
            &root,
            "skills/100x-demo/SKILL.md",
            "---\nname: 100x-demo\ndescription: Demo.\n---\n# Demo\n",
        );
        write(&root, "skills/100x-demo/references/a.md", "# A\n");
        let repo = Repo::from_dir(&root);
        let stamp = read_stamp(&repo).expect("reads").expect("stamp");
        assert_eq!(
            stamp.metadata,
            vec![
                ("author".to_owned(), "Acme".to_owned()),
                ("version".to_owned(), "2.0.1".to_owned()),
                (
                    "repository".to_owned(),
                    "https://github.com/Acme/tools".to_owned()
                ),
            ]
        );
        let findings: Vec<Finding> = validate_repo(&repo, true)
            .expect("validates")
            .into_iter()
            .filter(|finding| finding.rule == "skill-stamp")
            .collect();
        assert_eq!(
            findings.len(),
            5,
            "license, compatibility and the three metadata keys are each named"
        );
    }

    #[test]
    fn validate_prose_fails_padded_writing_and_passes_a_clean_folder() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(&box_, None, None, &[]);
        let (code, out, err) = crate::cli::tests::run_in(
            &root,
            box_.path(),
            &[
                "validate",
                "--prose",
                "--root",
                root.to_str().expect("utf8"),
            ],
        );
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("prose lint ok"));

        let slop = "In today's fast-paced world, it's important to note that this robust, seamless solution will delve into a rich tapestry of cutting-edge synergies. Let's dive in and unlock the full potential of your main-flow. ".repeat(12);
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(&box_, Some(&format!("{GOOD}\n{slop}\n")), None, &[]);
        let (code, out, err) = crate::cli::tests::run_in(
            &root,
            box_.path(),
            &[
                "validate",
                "--prose",
                "--root",
                root.to_str().expect("utf8"),
            ],
        );
        assert_eq!(code, 1, "{out}{err}");
        assert!(out.contains("prose-lint"), "{out}");
    }

    #[test]
    fn validate_with_no_root_passes_on_the_embedded_skills() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let (code, out, err) = crate::cli::tests::run_in(box_.path(), box_.path(), &["validate"]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("validate ok"), "{out}");
    }

    #[test]
    fn prose_lint_finding_keeps_upstream_key_order() {
        let plain = Finding::error("x.md", "skill-rules", "m");
        assert_eq!(
            serde_json::to_string(&plain.to_value()).expect("json"),
            r#"{"level":"error","file":"x.md","rule":"skill-rules","message":"m"}"#
        );
        let prose = Finding::error(".", "prose-lint", "m");
        assert_eq!(
            serde_json::to_string(&prose.to_value()).expect("json"),
            r#"{"level":"error","rule":"prose-lint","file":".","message":"m"}"#
        );
    }

    #[test]
    fn json_output_is_an_array_of_findings() {
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(
            &box_,
            Some(&GOOD.replace("name: 100x-demo", "name: other")),
            None,
            &[],
        );
        let (code, out, _) = crate::cli::tests::run_in(
            &root,
            box_.path(),
            &["validate", "--json", "--root", root.to_str().expect("utf8")],
        );
        assert_eq!(code, 1);
        let values: Vec<Value> = serde_json::from_str(&out).expect("json");
        assert_eq!(values[0]["level"], "error");
        assert_eq!(values[0]["rule"], "name-matches-folder");
    }

    #[test]
    fn lengths_and_tokens_count_utf16_units_as_upstream_does() {
        let body = "😀".repeat(10001);
        let text =
            format!("---\nname: 100x-demo\ndescription: Demo. Use when testing.\n---\n{body}\n");
        assert!(spec_rules(&text, &[]).contains(&"spec-body-tokens".to_owned()));

        let description = "😀".repeat(513);
        let text = format!(
            "---\nname: 100x-demo\ndescription: \"{description}\"\n---\n# Demo\n\nRead references/a.md before starting.\n"
        );
        let box_ = tempfile::tempdir().expect("tempdir");
        let root = repository(&box_, Some(&text), None, &[]);
        assert!(rules(&root).contains(&"description-length".to_owned()));
    }

    #[test]
    fn a_link_may_resolve_outside_the_repository_root() {
        let box_ = tempfile::tempdir().expect("dir");
        let root = box_.path().join("repo");
        write(
            &root,
            "skills/100x-demo/SKILL.md",
            "---\nname: 100x-demo\ndescription: Demo stage. Use when testing the validator with a sample skill.\n---\n# Demo\n\nRead references/a.md before starting. See [shared](../../../shared.md).\n",
        );
        write(&root, "skills/100x-demo/references/a.md", "# A\n\nBody.\n");
        fs::write(box_.path().join("shared.md"), "shared").expect("shared");

        assert!(!rules(&root).contains(&"link-missing".to_owned()));
    }

    #[test]
    fn a_finding_is_written_level_file_rule_message() {
        let finding = Finding::error("SKILL.md", "line-budget", "too long");
        assert_eq!(
            serde_json::to_string(&finding.to_value()).expect("json"),
            r#"{"level":"error","file":"SKILL.md","rule":"line-budget","message":"too long"}"#
        );
    }
}
