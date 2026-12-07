// Modified for Distill by Samuel Fajreldines, 2026.
//! Copying the project, running each planted defect, and writing what was
//! found (upstream `measure`, `report`, `record` and their helpers).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use super::plan::{self, BIGGEST_FILE, TIMEOUT_MOST};
use super::tokenizer::{Site, apply, sample, say};
use crate::tsv::Row;
use crate::{Ctx, Fail};

const OUTPUT_KEPT: usize = 20 * 1024;

/// One defect and what became of it.
#[derive(Debug, Clone)]
pub struct Defect {
    pub index: usize,
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub op: &'static str,
    pub from: String,
    pub to: String,
    pub label: String,
    pub seconds: f64,
    pub status: &'static str,
    pub how: String,
    pub output: String,
    pub timed_out: bool,
    pub exit: Option<i32>,
}

fn number_value(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9e15 {
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

impl Defect {
    fn new(index: usize, site: &Site) -> Self {
        Self {
            index,
            file: site.file.clone(),
            line: site.line,
            col: site.col,
            op: site.op,
            from: site.from.clone(),
            to: site.to.clone(),
            label: if site.why.is_empty() {
                say(site)
            } else {
                format!("edit: {}", site.why)
            },
            seconds: 0.0,
            status: "survived",
            how: String::new(),
            output: String::new(),
            timed_out: false,
            exit: None,
        }
    }

    pub fn json(&self) -> Value {
        let mut map = Map::new();
        map.insert("index".into(), Value::from(self.index));
        map.insert("file".into(), Value::from(self.file.clone()));
        map.insert("line".into(), Value::from(self.line));
        map.insert("col".into(), Value::from(self.col));
        map.insert("op".into(), Value::from(self.op));
        map.insert("from".into(), Value::from(self.from.clone()));
        map.insert("to".into(), Value::from(self.to.clone()));
        map.insert("label".into(), Value::from(self.label.clone()));
        map.insert("seconds".into(), number_value(self.seconds));
        map.insert("status".into(), Value::from(self.status));
        map.insert("how".into(), Value::from(self.how.clone()));
        if self.status == "killed" {
            map.insert("timedOut".into(), Value::from(self.timed_out));
            map.insert("exit".into(), self.exit.map_or(Value::Null, Value::from));
        }
        Value::Object(map)
    }
}

/// What a measure found, or why it would not measure.
#[derive(Debug, Default)]
pub struct Measured {
    pub errors: Vec<String>,
    pub reason: Option<String>,
    pub id: String,
    pub command: String,
    pub files: Vec<String>,
    pub lines: Option<(usize, usize)>,
    pub seed: u32,
    pub max: Option<usize>,
    pub edits: bool,
    pub possible: usize,
    pub planted: usize,
    pub killed: usize,
    pub survived: usize,
    pub invalid: usize,
    pub timed_out: usize,
    pub score: Option<f64>,
    pub score_without_timeouts: Option<f64>,
    pub baseline_seconds: f64,
    pub results: Vec<Defect>,
    pub kept: Option<PathBuf>,
}

impl Measured {
    fn refused(errors: Vec<String>, reason: Option<&str>) -> Self {
        Self {
            errors,
            reason: reason.map(str::to_owned),
            ..Self::default()
        }
    }

    /// The JSON a `--json` run prints: the counts, then every defect.
    pub fn json(&self) -> Value {
        let mut map = Map::new();
        map.insert("errors".into(), Value::Array(Vec::new()));
        map.insert("id".into(), Value::from(self.id.clone()));
        map.insert("command".into(), Value::from(self.command.clone()));
        map.insert(
            "files".into(),
            Value::Array(self.files.iter().cloned().map(Value::from).collect()),
        );
        map.insert(
            "lines".into(),
            match self.lines {
                None => Value::Null,
                Some((from, to)) => {
                    let mut lines = Map::new();
                    lines.insert("from".into(), Value::from(from));
                    lines.insert("to".into(), Value::from(to));
                    Value::Object(lines)
                }
            },
        );
        map.insert("seed".into(), Value::from(self.seed));
        map.insert("max".into(), self.max.map_or(Value::Null, Value::from));
        map.insert("edits".into(), Value::from(self.edits));
        map.insert("possible".into(), Value::from(self.possible));
        map.insert("planted".into(), Value::from(self.planted));
        map.insert("killed".into(), Value::from(self.killed));
        map.insert("survived".into(), Value::from(self.survived));
        map.insert("invalid".into(), Value::from(self.invalid));
        map.insert("timedOut".into(), Value::from(self.timed_out));
        map.insert("score".into(), self.score.map_or(Value::Null, number_value));
        map.insert(
            "scoreWithoutTimeouts".into(),
            self.score_without_timeouts
                .map_or(Value::Null, number_value),
        );
        map.insert(
            "baselineSeconds".into(),
            number_value(self.baseline_seconds),
        );
        if let Some(kept) = &self.kept {
            map.insert(
                "kept".into(),
                Value::from(kept.to_string_lossy().into_owned()),
            );
        }
        map.insert(
            "defects".into(),
            Value::Array(self.results.iter().map(Defect::json).collect()),
        );
        Value::Object(map)
    }

    /// The counts, without the defects, for `--all` and its JSON.
    pub fn counts_json(&self) -> Map<String, Value> {
        match self.json() {
            Value::Object(mut map) => {
                map.remove("defects");
                map
            }
            _ => Map::new(),
        }
    }
}

/// The options one measure takes from the command line.
#[derive(Debug, Clone, Default)]
pub struct MeasureOptions {
    pub files: Vec<String>,
    pub lines: Option<(usize, usize)>,
    pub max: usize,
    pub seed: u32,
    pub jobs: usize,
    pub timeout_sec: Option<u32>,
    pub edits_file: Option<String>,
    pub keep: bool,
    pub quiet: bool,
}

#[derive(Debug)]
struct Ran {
    status: Option<i32>,
    timed_out: bool,
    output: String,
    seconds: f64,
}

fn cap_output(output: &mut String) {
    if output.len() > 8_000_000 {
        let mut cut = output.len() - 4_000_000;
        while cut < output.len() && !output.is_char_boundary(cut) {
            cut += 1;
        }
        *output = output[cut..].to_owned();
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "each mutant child is waited on or killed on timeout before the function returns"
)]
fn run_command(cwd: &Path, command: &str, timeout_ms: u64) -> Result<Ran, Fail> {
    let started = Instant::now();
    let mut process = if cfg!(windows) {
        let mut process = Command::new("cmd");
        process.arg("/C").arg(command);
        process
    } else {
        let mut process = Command::new("sh");
        process.arg("-c").arg(command);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            process.process_group(0);
        }
        process
    };
    let mut child = process
        .current_dir(cwd)
        .env_remove("NODE_TEST_CONTEXT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stream) = stdout {
            let _ = stream.read_to_end(&mut bytes);
        }
        bytes
    });
    let err_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stream) = stderr {
            let _ = stream.read_to_end(&mut bytes);
        }
        bytes
    });
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None => {
                if started.elapsed() >= Duration::from_millis(timeout_ms) {
                    let pid = child.id();
                    #[cfg(unix)]
                    {
                        let _ = Command::new("kill")
                            .args(["-KILL", &format!("-{pid}")])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    #[cfg(windows)]
                    {
                        let _ = Command::new("taskkill")
                            .args(["/pid", &pid.to_string(), "/T", "/F"])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    let mut output = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).into_owned();
    cap_output(&mut output);
    output.push_str(&String::from_utf8_lossy(
        &err_reader.join().unwrap_or_default(),
    ));
    cap_output(&mut output);
    Ok(Ran {
        status: status.and_then(|status| status.code()),
        timed_out,
        output,
        seconds: started.elapsed().as_millis() as f64 / 1000.0,
    })
}

fn syntax_problem(file: &Path) -> Option<String> {
    let result = Command::new("node")
        .arg("--check")
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if result.status.success() {
        return None;
    }
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    Some(
        stderr
            .lines()
            .find(|line| line.contains("Error"))
            .unwrap_or("it does not parse")
            .trim()
            .to_owned(),
    )
}

fn without_slashes(folder: &str) -> &str {
    folder.trim_end_matches(['/', '\\'])
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn real_path(folder: &Path) -> PathBuf {
    dunce::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn file_url(folder: &Path) -> String {
    let text = folder.to_string_lossy().replace('\\', "/");
    let mut encoded = String::from("file://");
    for byte in text.bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':');
        if keep {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded.trim_end_matches('/').to_owned()
}

fn machine_places(copy: &Path, root: &Path) -> Vec<(String, &'static str)> {
    let tmp = std::env::temp_dir();
    let mut places: Vec<(PathBuf, &'static str)> = vec![
        (copy.to_path_buf(), "<project>"),
        (
            copy.parent()
                .map_or_else(|| copy.to_path_buf(), Path::to_path_buf),
            "<tmp>",
        ),
        (normalize(root), "<project>"),
        (real_path(&normalize(root)), "<project>"),
        (real_path(&tmp), "<tmp>"),
        (tmp.clone(), "<tmp>"),
    ];
    if let Some(home) = home_dir() {
        places.push((home, "~"));
    }
    let mut spellings = Vec::new();
    for (folder, word) in places {
        let text = folder.to_string_lossy().into_owned();
        let text = if without_slashes(&text).is_empty() {
            text
        } else {
            without_slashes(&text).to_owned()
        };
        let resolved = normalize(Path::new(&text));
        if !Path::new(&text).is_absolute() || resolved.parent().is_none() {
            continue;
        }
        spellings.push((text.clone(), word));
        spellings.push((text.replace('\\', "/"), word));
        spellings.push((
            file_url(Path::new(&text)),
            if word == "<project>" {
                "file://<project>"
            } else if word == "<tmp>" {
                "file://<tmp>"
            } else {
                "file://~"
            },
        ));
    }
    spellings.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    spellings
}

fn name_goes_on(text: &str, at: usize) -> bool {
    let mut chars = text[at..].chars();
    match chars.next() {
        Some(c) if c.is_alphanumeric() || matches!(c, '_' | '%' | '-') => true,
        Some('.') => chars
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_')),
        _ => false,
    }
}

fn write_place(text: &str, name: &str, word: &str) -> String {
    let mut written = String::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find(name) {
        let at = from + offset;
        written.push_str(&text[from..at]);
        if name_goes_on(text, at + name.len()) {
            written.push_str(name);
        } else {
            written.push_str(word);
        }
        from = at + name.len();
    }
    written.push_str(&text[from..]);
    written
}

fn tail(text: &str, copy: &Path, root: &Path) -> String {
    let mut output = text.to_owned();
    for (name, word) in machine_places(copy, root) {
        output = write_place(&output, &name, word);
    }
    let lines: Vec<&str> = output.trim().split('\n').collect();
    let kept = lines[lines.len().saturating_sub(200)..].join("\n");
    if kept.len() > OUTPUT_KEPT {
        let mut cut = kept.len() - OUTPUT_KEPT;
        while cut < kept.len() && !kept.is_char_boundary(cut) {
            cut += 1;
        }
        kept[cut..].to_owned()
    } else {
        kept
    }
}

fn left_out(root: &Path) -> String {
    let Some(listed) = crate::git::git(
        root,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    ) else {
        return String::new();
    };
    let names: Vec<&str> = listed
        .split('\0')
        .filter(|name| !name.is_empty() && *name != "node_modules/")
        .collect();
    if names.is_empty() {
        return String::new();
    }
    let many = names.len() > 1;
    let shown = names.iter().take(5).copied().collect::<Vec<_>>().join(", ");
    let shown = if names.len() > 5 {
        format!("{shown} and {} more", names.len() - 5)
    } else {
        shown
    };
    format!(
        "\n  The copy holds the files git lists, with node_modules linked. {} in the project and not in the copy, because git ignores {}: {shown}. A check that reads one of them is red in the copy and green in the project",
        if many { "These are" } else { "This is" },
        if many { "them" } else { "it" }
    )
}

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn make_temp(prefix: &str) -> std::io::Result<PathBuf> {
    let base = real_path(&std::env::temp_dir());
    for _ in 0..1000 {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.subsec_nanos());
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let name = format!("{prefix}{:x}{:x}{n:x}", std::process::id(), stamp);
        let path = base.join(name);
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other("no temporary folder could be made"))
}

fn copy_project(root: &Path, dest: &Path) -> Result<(), Fail> {
    let mut files: Vec<String> = Vec::new();
    match crate::git::git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    ) {
        Some(listed) => {
            files = listed
                .split('\0')
                .filter(|file| !file.is_empty())
                .map(str::to_owned)
                .collect();
        }
        None => {
            let mut names: Vec<String> = fs::read_dir(root)?
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                if crate::verify::SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                crate::verify::walk(root, &name, &mut files);
            }
        }
    }
    fs::create_dir_all(dest)?;
    let mut seen = HashSet::new();
    for file in files {
        if !seen.insert(file.clone()) {
            continue;
        }
        let from = root.join(&file);
        let Ok(meta) = fs::symlink_metadata(&from) else {
            continue;
        };
        if meta.is_dir() || (meta.is_file() && meta.len() > 50 * 1024 * 1024) {
            continue;
        }
        let to = dest.join(&file);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
            #[cfg(windows)]
            {
                let _ = &from;
                return Err(Fail::new(
                    "a link in the project cannot be copied into the mutation copy on Windows, because Distill does not make junctions here. Remove the link, or run on macOS or Linux.",
                ));
            }
        } else {
            fs::copy(&from, &to)?;
        }
    }
    let modules = root.join("node_modules");
    if modules.exists() && !dest.join("node_modules").exists() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&modules, dest.join("node_modules"))?;
        #[cfg(windows)]
        {
            return Err(Fail::new(
                "node_modules is linked with a junction upstream, and Distill does not make one on Windows. Run on macOS or Linux, or remove node_modules and install it inside the copy.",
            ));
        }
    }
    Ok(())
}

struct Cleanup {
    path: Option<PathBuf>,
    keep: bool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.keep
            && let Some(path) = &self.path
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}

struct Progress {
    said: Instant,
    done: usize,
    alive: usize,
    of: usize,
    began: Instant,
}

fn valid_parses(files: &[String], copy: &Path) -> HashMap<String, bool> {
    files
        .iter()
        .map(|file| {
            let checked =
                plan::is_syntax_checked(file) && syntax_problem(&copy.join(file)).is_none();
            (file.clone(), checked)
        })
        .collect()
}

/// Plants the defects and counts. Never writes in the project; the copies live
/// under the system temp folder and are removed when it is done.
pub fn measure(
    ctx: &mut Ctx<'_>,
    root: &Path,
    row: &Row,
    options: MeasureOptions,
) -> Result<Measured, Fail> {
    let id = row.get("id").map_or("", String::as_str).to_owned();
    let command = row
        .get("command")
        .map_or("", String::as_str)
        .trim()
        .to_owned();
    if row.get("kind").map_or("", String::as_str) == "waived" || command.is_empty() {
        return Ok(Measured::refused(
            vec![format!(
                "{id} has no command to run, so there is nothing to measure"
            )],
            None,
        ));
    }
    let mut targets;
    let mut all;
    if let Some(edits_file) = &options.edits_file {
        let edits = plan::read_edits(root, &ctx.cwd, row, edits_file);
        if !edits.errors.is_empty() {
            return Ok(Measured::refused(edits.errors, None));
        }
        all = edits.sites;
        let mut seen = HashSet::new();
        targets = all
            .iter()
            .filter(|site| seen.insert(site.file.clone()))
            .map(|site| site.file.clone())
            .collect::<Vec<_>>();
    } else {
        let chosen = plan::choose_targets(root, row, &options.files);
        if !chosen.errors.is_empty() {
            return Ok(Measured::refused(chosen.errors, chosen.reason));
        }
        targets = chosen.files;
        all = Vec::new();
        let (from, to) = options.lines.unwrap_or((1, usize::MAX));
        for file in &targets {
            let full = root.join(file);
            if fs::metadata(&full).map_or(true, |meta| meta.len() > BIGGEST_FILE) {
                continue;
            }
            let source = fs::read_to_string(&full)?;
            all.extend(super::tokenizer::sites_of(
                &source,
                super::tokenizer::Region { file, from, to },
            ));
        }
        if all.is_empty() {
            return Ok(Measured::refused(
                vec![format!(
                    "no edit this command knows how to make was found in {}{}. Check --lines, or write the edits yourself with --edits <file>",
                    targets.join(", "),
                    options
                        .lines
                        .map(|(from, to)| format!(" between lines {from} and {to}"))
                        .unwrap_or_default()
                )],
                Some("no-code"),
            ));
        }
    }
    let planted = if options.edits_file.is_some() {
        all.iter().take(1000).cloned().collect::<Vec<_>>()
    } else {
        sample(all.clone(), options.max, options.seed)
    };
    let sources: HashMap<String, String> = targets
        .iter()
        .map(|file| {
            let source = fs::read_to_string(root.join(file)).unwrap_or_default();
            (file.clone(), source)
        })
        .collect();

    let base = make_temp("verify-mutate-")?;
    let mut cleanup = Cleanup {
        path: Some(base.clone()),
        keep: options.keep,
    };
    let mut keep_answer = |result: &mut Measured| {
        if options.keep {
            result.kept = Some(base.clone());
            cleanup.keep = true;
        }
    };
    let workers = 1usize.max(options.jobs.min(planted.len()));
    let mut copies = Vec::new();
    for n in 0..workers {
        let copy = base.join(format!("copy-{n}"));
        copy_project(root, &copy)?;
        copies.push(copy);
    }
    if !options.quiet {
        ctx.say(format!("$ {command}"));
    }
    let baseline_timeout = options.timeout_sec.unwrap_or(TIMEOUT_MOST);
    let first = run_command(&copies[0], &command, u64::from(baseline_timeout) * 1000)?;
    let verdict = crate::verify::verdict_of(
        row,
        first.status,
        first.timed_out,
        f64::from(baseline_timeout),
        &first.output,
    );
    if !verdict.ok {
        let tailed = tail(&first.output, &copies[0], root);
        let lines: Vec<&str> = tailed.split('\n').collect();
        let last = lines[lines.len().saturating_sub(6)..]
            .iter()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut result = Measured::refused(
            vec![format!(
                "the check is red on the code as it is ({}), so there is nothing to measure against. Fix it first: 100x verify run {id}. Its last lines:\n{last}{}",
                verdict.note,
                left_out(root)
            )],
            Some("red"),
        );
        keep_answer(&mut result);
        return Ok(result);
    }
    let limit = limit_of(first.seconds, options.timeout_sec);
    let parses = Arc::new(valid_parses(&targets, &copies[0]));
    let sources = Arc::new(sources);
    let queue = Arc::new(Mutex::new(
        planted
            .iter()
            .enumerate()
            .map(|(index, site)| (index, site.clone()))
            .collect::<VecDeque<_>>(),
    ));
    let results: Arc<Mutex<Vec<Option<Defect>>>> =
        Arc::new(Mutex::new((0..planted.len()).map(|_| None).collect()));
    let row = Arc::new(row.clone());
    let progress = Arc::new(Mutex::new(Progress {
        said: Instant::now(),
        done: 0,
        alive: 0,
        of: planted.len(),
        began: Instant::now(),
    }));
    let failure: Arc<Mutex<Option<Fail>>> = Arc::new(Mutex::new(None));
    let progress_out: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for copy in copies {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        let sources = Arc::clone(&sources);
        let parses = Arc::clone(&parses);
        let row = Arc::clone(&row);
        let progress = Arc::clone(&progress);
        let failure = Arc::clone(&failure);
        let progress_out = Arc::clone(&progress_out);
        let command = command.clone();
        let root = root.to_path_buf();
        let quiet = options.quiet;
        handles.push(std::thread::spawn(move || {
            loop {
                let job = match queue.lock() {
                    Ok(mut queue) => queue.pop_front(),
                    Err(_) => None,
                };
                let Some((index, site)) = job else {
                    break;
                };
                let outcome = run_one(
                    &copy, &root, &row, &sources, &parses, &command, limit, index, &site,
                );
                let item = match outcome {
                    Ok(item) => item,
                    Err(error) => {
                        if let Ok(mut failure) = failure.lock() {
                            *failure = Some(error);
                        }
                        break;
                    }
                };
                if let Ok(mut results) = results.lock() {
                    results[index] = Some(item.clone());
                }
                if let Ok(mut state) = progress.lock() {
                    state.done += 1;
                    if item.status == "survived" {
                        state.alive += 1;
                    }
                    let now = Instant::now();
                    if !quiet
                        && (state.done == state.of
                            || now.duration_since(state.said) >= Duration::from_secs(5))
                    {
                        state.said = now;
                        if let Ok(mut out) = progress_out.lock() {
                            out.push(format!(
                                "  {} of {} defects run, {} alive, {} s\n",
                                state.done,
                                state.of,
                                state.alive,
                                state.began.elapsed().as_secs()
                            ));
                        }
                    }
                }
            }
        }));
    }
    for handle in handles {
        let _ = handle.join();
    }
    if let Ok(lines) = progress_out.lock() {
        for line in lines.iter() {
            let _ = ctx.err.write_all(line.as_bytes());
        }
    }
    if let Ok(mut failure) = failure.lock()
        && let Some(error) = failure.take()
    {
        return Err(error);
    }
    let results: Vec<Defect> = results
        .lock()
        .map(|results| results.iter().flatten().cloned().collect())
        .unwrap_or_default();
    let count = |status: &str| results.iter().filter(|item| item.status == status).count();
    let killed = count("killed");
    let survived = count("survived");
    let invalid = count("invalid");
    let timed_out = results.iter().filter(|item| item.timed_out).count();
    let ran = killed + survived;
    let mut result = Measured {
        errors: Vec::new(),
        reason: None,
        id,
        command,
        files: std::mem::take(&mut targets),
        lines: options.lines,
        seed: options.seed,
        max: if options.edits_file.is_some() {
            None
        } else {
            Some(options.max)
        },
        edits: options.edits_file.is_some(),
        possible: all.len(),
        planted: planted.len(),
        killed,
        survived,
        invalid,
        timed_out,
        score: (ran > 0).then(|| killed as f64 / ran as f64),
        score_without_timeouts: (ran > 0).then(|| (killed as f64 - timed_out as f64) / ran as f64),
        baseline_seconds: first.seconds,
        results,
        kept: None,
    };
    keep_answer(&mut result);
    Ok(result)
}

#[allow(
    clippy::too_many_arguments,
    reason = "each argument is one value the run needs and there is no shared context type upstream"
)]
fn run_one(
    copy: &Path,
    root: &Path,
    row: &Row,
    sources: &HashMap<String, String>,
    parses: &HashMap<String, bool>,
    command: &str,
    limit_sec: u32,
    index: usize,
    site: &Site,
) -> Result<Defect, Fail> {
    let target = copy.join(&site.file);
    let original = sources.get(&site.file).cloned().unwrap_or_default();
    let mut item = Defect::new(index, site);
    let outcome = (|| -> Result<(), Fail> {
        fs::write(&target, apply(&original, site))?;
        let problem = if parses.get(&site.file).copied().unwrap_or(false) {
            syntax_problem(&target)
        } else {
            None
        };
        if let Some(problem) = problem {
            item.status = "invalid";
            item.how = problem;
            return Ok(());
        }
        let ran = run_command(copy, command, u64::from(limit_sec) * 1000)?;
        let verdict = crate::verify::verdict_of(
            row,
            ran.status,
            ran.timed_out,
            f64::from(limit_sec),
            &ran.output,
        );
        item.seconds = ran.seconds;
        if !verdict.ok {
            item.status = "killed";
            item.how = verdict.note;
            item.timed_out = ran.timed_out;
            item.output = tail(&ran.output, copy, root);
            item.exit = ran.status;
        }
        Ok(())
    })();
    let restored = fs::write(&target, &original);
    outcome?;
    restored?;
    Ok(item)
}

fn display_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn percent(value: f64) -> String {
    format!("{}%", display_number((value * 1000.0).round() / 10.0))
}

fn where_of(item: &Defect) -> String {
    format!("{}:{}", item.file, item.line)
}

/// The seconds one planted defect may run.
pub fn limit_of(baseline_seconds: f64, timeout_sec: Option<u32>) -> u32 {
    if let Some(timeout) = timeout_sec {
        return timeout;
    }
    let formula = (baseline_seconds * 3.0 + 5.0).ceil();
    (formula.max(10.0) as u32).min(TIMEOUT_MOST)
}

/// Whether a run scored under the floor that `--min` names.
pub fn under_floor(result: &Measured, min: Option<f64>) -> bool {
    let Some(min) = min else {
        return false;
    };
    let Some(score) = result.score else {
        return false;
    };
    let without = result.score_without_timeouts.unwrap_or(score);
    without * 100.0 < min - 1e-9
}

pub const NEXT: &str = "next. Read each survivor: is it a gap in the check, or an edit that changes nothing? For a gap, add a case that fails with that defect in, then run this again. --min <percent> makes a lower score exit 1.";

pub const LIMIT: &str = "What this cannot show. A survivor is a defect the check did not notice, or an edit that changes nothing a person could see (an equivalent defect). Only a reader can tell which.\nA count is about the defects planted and says nothing about the ones that were not.\nEdits are single and come from a fixed list, so a defect that needs two is not measured.\nThe automatic edits read JavaScript and TypeScript. --edits takes a list of edits for any other language.";

/// The counts, in the words a person reads.
pub fn summary(result: &Measured) -> Vec<String> {
    let mut lines = Vec::new();
    let planted = if result.possible > result.planted {
        format!(
            "planted {} of {} possible edits (sampled, seed {}, at most {})",
            result.planted,
            result.possible,
            result.seed,
            match result.max {
                Some(max) => max.to_string(),
                None => "null".to_owned(),
            }
        )
    } else if result.edits {
        format!("planted {} edits from the list you wrote", result.planted)
    } else {
        format!(
            "planted {} edits, every one this command can make here",
            result.planted
        )
    };
    lines.push(format!("{planted}."));
    lines.push(format!(
        "killed    {}{}. The check failed on a planted defect.",
        result.killed,
        if result.timed_out > 0 {
            format!(" ({} by a timeout)", result.timed_out)
        } else {
            String::new()
        }
    ));
    lines.push(format!(
        "survived  {}. The check passed with the defect in place.",
        result.survived
    ));
    lines.push(format!(
        "invalid   {}. The edit left code that does not parse, so it was not run.",
        result.invalid
    ));
    let ran = result.killed + result.survived;
    let slow = if result.timed_out > 0 {
        format!(
            " Without the {} that only ran out of time: {} of {}, {}.",
            result.timed_out,
            result.killed.saturating_sub(result.timed_out),
            ran,
            percent(result.score_without_timeouts.unwrap_or(0.0))
        )
    } else {
        String::new()
    };
    lines.push(match result.score {
        None => "score     none. No defect reached the check.".to_owned(),
        Some(score) => format!(
            "score     {} of {} caught of the defects that ran, {}.{slow}",
            result.killed,
            ran,
            percent(score)
        ),
    });
    lines
}

/// The report of one run.
pub fn report(
    result: &Measured,
    replaced: Option<&str>,
    title: Option<&str>,
    limit: bool,
    next: bool,
) -> String {
    let mut out = vec![
        title
            .map(str::to_owned)
            .unwrap_or_else(|| format!("mutate {}", result.id)),
        format!(
            "files {}{}",
            result.files.join(", "),
            result
                .lines
                .map(|(from, to)| format!(" (lines {from} to {to})"))
                .unwrap_or_default()
        ),
    ];
    out.extend(summary(result));
    let survivors: Vec<&Defect> = result
        .results
        .iter()
        .filter(|item| item.status == "survived")
        .collect();
    if !survivors.is_empty() {
        out.push(String::new());
        out.push("survivors. Each is a defect the check did not notice.".to_owned());
        for item in survivors {
            out.push(format!("  {}  {}", where_of(item), item.label));
        }
        if next {
            out.push(String::new());
            out.push(NEXT.to_owned());
        }
    }
    let invalid: Vec<&Defect> = result
        .results
        .iter()
        .filter(|item| item.status == "invalid")
        .collect();
    if !invalid.is_empty() {
        out.push(String::new());
        out.push("invalid, not run:".to_owned());
        for item in invalid.iter().take(10) {
            out.push(format!(
                "  {}  {}. {}",
                where_of(item),
                item.label,
                item.how
            ));
        }
        if invalid.len() > 10 {
            out.push(format!("  and {} more", invalid.len() - 10));
        }
    }
    if let Some(replaced) = replaced {
        out.push(String::new());
        out.push(replaced.to_owned());
    }
    if let Some(kept) = &result.kept {
        out.push(String::new());
        out.push(format!(
            "The copies are kept in {}. Delete that folder when you are done with it.",
            kept.display()
        ));
    }
    if limit {
        out.push(String::new());
        out.push(LIMIT.to_owned());
    }
    out.join("\n")
}

/// What a record wrote into the project.
#[derive(Debug, Default)]
pub struct Recorded {
    pub written: Vec<String>,
    pub red_note: String,
    pub kept: bool,
}

/// Writes the full report, the first caught defect as the failing run, and one
/// line of history. The ledger row itself is not changed.
pub fn record(
    root: &Path,
    row: &Row,
    result: &Measured,
    replace_red: bool,
    shared_with: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Recorded, Fail> {
    let cell = |key: &str| row.get(key).map_or("", String::as_str);
    let id = cell("id");
    let command = cell("command");
    let mut written = Vec::new();
    let mut kept = false;
    let file = crate::verify::mutation_file(root, id);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let every: Vec<String> = result
        .results
        .iter()
        .map(|item| {
            let tail = if item.status == "killed" || item.status == "invalid" {
                format!(". {}", item.how)
            } else {
                String::new()
            };
            format!(
                "  {:<8}  {}  {}{tail}",
                item.status,
                where_of(item),
                item.label
            )
        })
        .collect();
    let parts: Vec<String> = match shared_with {
        Some(shared) => {
            let other = crate::paths::relative(root, &crate::verify::mutation_file(root, shared));
            let mut parts = vec![
                format!("$ {command}"),
                format!("mutate {id}"),
                format!(
                    "measured together with {shared}, which has the same command and covers the same code. The full report is in {other}."
                ),
            ];
            parts.extend(summary(result));
            parts.push(String::new());
            parts.push(LIMIT.to_owned());
            parts
        }
        None => [
            vec![format!("$ {command}")],
            report(result, None, Some(&format!("mutate {id}")), true, true)
                .split('\n')
                .map(str::to_owned)
                .collect(),
            vec![String::new(), "every defect".to_owned()],
            every,
        ]
        .concat(),
    };
    let full = format!("{}\n", parts.join("\n"));
    fs::write(&file, full)?;
    written.push(crate::paths::relative(root, &file));

    let proof = result
        .results
        .iter()
        .find(|item| item.status == "killed" && !item.timed_out && !item.output.trim().is_empty());
    let red_note;
    if let Some(proof) = proof {
        let named = cell("red");
        let target = if !named.is_empty()
            && !Path::new(named).is_absolute()
            && !named.split('/').any(|part| part == "..")
        {
            root.join(named)
        } else {
            crate::verify::red_file(root, id)
        };
        let old = target
            .exists()
            .then(|| fs::read_to_string(&target).unwrap_or_default())
            .map(|text| crate::verify::read_red_run(&text));
        let name = crate::paths::relative(root, &target);
        if old
            .as_ref()
            .is_some_and(|old| old.by == crate::verify::RedBy::Hand)
            && !replace_red
        {
            kept = true;
            red_note = format!(
                "{name} holds a failing run typed by hand and was kept. Add --replace-red to replace it with the first defect this run caught."
            );
        } else {
            let defect = format!("{} {}", where_of(proof), proof.label);
            let body = format!(
                "FAIL  {id}. a planted defect made the check fail at {}: {} ({})\n{}\n",
                where_of(proof),
                proof.label,
                proof.how,
                proof.output
            );
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(
                &target,
                crate::verify::red_run(command, &defect, proof.exit, &body),
            )?;
            written.push(name.clone());
            red_note = format!(
                "{name} now holds the first defect caught, made by this command for this command, with a digest of its output."
            );
        }
    } else {
        red_note =
            "no killed defect printed a failure the run could keep, so verify/red was not written."
                .to_owned();
    }
    let note = format!(
        "killed {}{}, survived {}, invalid {}. {} planted{}. Report in {}",
        result.killed,
        if result.timed_out > 0 {
            format!(" ({} by a timeout)", result.timed_out)
        } else {
            String::new()
        },
        result.survived,
        result.invalid,
        result.planted,
        if result.possible > result.planted {
            format!(" of {} possible, seed {}", result.possible, result.seed)
        } else {
            String::new()
        },
        written.first().map_or("", String::as_str)
    );
    let mut history = Row::new();
    history.insert("id".to_owned(), id.to_owned());
    history.insert("event".to_owned(), "mutate".to_owned());
    history.insert("commit".to_owned(), crate::git::head_short(root));
    history.insert(
        "hash".to_owned(),
        crate::verify::hash_covers(root, &crate::verify::split_covers(cell("covers"))),
    );
    history.insert("note".to_owned(), note);
    history.insert(
        "result".to_owned(),
        match result.score {
            None => "none ran".to_owned(),
            Some(_) => format!(
                "killed {} of {}",
                result.killed,
                result.killed + result.survived
            ),
        },
    );
    crate::verify::append_history(root, &history, now)?;
    Ok(Recorded {
        written,
        red_note,
        kept,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn defect(status: &'static str, line: usize, label: &str) -> Defect {
        Defect {
            index: line,
            file: "lib/pay.mjs".to_owned(),
            line,
            col: 1,
            op: "compare",
            from: "<".to_owned(),
            to: "<=".to_owned(),
            label: label.to_owned(),
            seconds: 0.1,
            status,
            how: if status == "killed" {
                "exit 1".to_owned()
            } else {
                String::new()
            },
            output: if status == "killed" {
                "FAIL  pay. no\n".to_owned()
            } else {
                String::new()
            },
            timed_out: false,
            exit: (status == "killed").then_some(1),
        }
    }

    fn result(results: Vec<Defect>) -> Measured {
        let killed = results
            .iter()
            .filter(|item| item.status == "killed")
            .count();
        let survived = results
            .iter()
            .filter(|item| item.status == "survived")
            .count();
        let invalid = results
            .iter()
            .filter(|item| item.status == "invalid")
            .count();
        let ran = killed + survived;
        Measured {
            id: "order".to_owned(),
            command: "node check.mjs".to_owned(),
            files: vec!["lib/pay.mjs".to_owned()],
            seed: 1,
            max: Some(300),
            possible: results.len(),
            planted: results.len(),
            killed,
            survived,
            invalid,
            score: (ran > 0).then(|| killed as f64 / ran as f64),
            score_without_timeouts: (ran > 0).then(|| killed as f64 / ran as f64),
            results,
            ..Measured::default()
        }
    }

    #[test]
    fn a_report_with_no_survivor_has_no_next_step_and_one_with_survivors_lists_them() {
        let clean = result(vec![defect("killed", 3, "compare: < becomes <=")]);
        let text = report(&clean, None, None, true, true);
        assert!(!text.lines().any(|line| line.starts_with("next. ")));
        assert!(text.contains("score     1 of 1 caught of the defects that ran, 100%."));
        let alive = result(vec![defect("survived", 3, "compare: < becomes <=")]);
        assert!(report(&alive, None, None, true, true).contains("next. Read each survivor"));
        assert!(!report(&alive, None, None, true, false).contains("next. "));
        assert!(text.contains("What this cannot show."));
        assert!(!report(&clean, None, None, false, true).contains("What this cannot show"));
    }

    #[test]
    fn what_did_not_parse_is_listed_ten_at_most_and_the_score_counts_timeouts_beside_it() {
        let mut broken = result(vec![defect("killed", 3, "compare: edit 0")]);
        broken.invalid = 12;
        broken.planted = 13;
        broken.possible = 13;
        for number in 0..12 {
            let mut item = defect("invalid", 10 + number, &format!("compare: edit {number}"));
            item.how = "SyntaxError: unexpected token".to_owned();
            item.status = "invalid";
            broken.results.push(item);
        }
        let listed = report(&broken, None, None, true, true);
        assert_eq!(
            listed
                .lines()
                .filter(|line| line.starts_with("  lib/pay.mjs:") && line.contains("SyntaxError"))
                .count(),
            10
        );
        assert!(listed.contains("\n  and 2 more\n"));
        let mut slow = result(vec![
            defect("killed", 1, "compare: a"),
            defect("killed", 2, "compare: b"),
            defect("killed", 3, "compare: c"),
            defect("survived", 4, "compare: d"),
        ]);
        slow.timed_out = 2;
        slow.score = Some(0.75);
        slow.score_without_timeouts = Some(0.25);
        let text = report(&slow, None, None, true, true);
        assert!(text.contains("score     3 of 4 caught of the defects that ran, 75%. Without the 2 that only ran out of time: 1 of 4, 25%."));
        assert!(
            text.contains("killed    3 (2 by a timeout). The check failed on a planted defect.")
        );
        assert!(
            !report(
                &result(vec![defect("killed", 1, "x")]),
                None,
                None,
                true,
                true
            )
            .contains("Without the")
        );
    }

    #[test]
    fn a_kept_folder_is_named_and_a_replaced_failing_run_is_said() {
        let mut clean = result(vec![defect("killed", 3, "compare: < becomes <=")]);
        clean.kept = Some(PathBuf::from("/tmp/verify-mutate-abc"));
        assert!(report(&clean, None, None, true, true).contains(
            "The copies are kept in /tmp/verify-mutate-abc. Delete that folder when you are done with it."
        ));
        let said = report(
            &result(vec![defect("killed", 3, "x")]),
            Some("verify/red/order.txt now holds the first defect caught."),
            None,
            true,
            true,
        );
        assert!(said.contains("\n\nverify/red/order.txt now holds the first defect caught."));
        assert!(!said.contains("\n\n\n"));
    }

    #[test]
    fn the_limit_is_three_times_the_unmodified_run_plus_five_seconds_from_ten_to_six_hundred() {
        assert_eq!(limit_of(0.1, None), 10);
        assert_eq!(limit_of(1.0, None), 10);
        assert_eq!(limit_of(2.0, None), 11);
        assert_eq!(limit_of(2.2, None), 12);
        assert_eq!(limit_of(100.0, None), 305);
        assert_eq!(limit_of(199.0, None), 600);
        assert_eq!(limit_of(100.0, Some(7)), 7);
    }

    fn scored(killed: usize, survived: usize, timed_out: usize) -> Measured {
        let ran = killed + survived;
        Measured {
            killed,
            survived,
            timed_out,
            score: (ran > 0).then(|| killed as f64 / ran as f64),
            score_without_timeouts: (ran > 0)
                .then(|| (killed as f64 - timed_out as f64) / ran as f64),
            ..Measured::default()
        }
    }

    #[test]
    fn a_floor_is_missed_only_by_the_score_without_the_timeouts() {
        assert!(!under_floor(&scored(8, 2, 0), Some(80.0)));
        assert!(!under_floor(&scored(29, 21, 0), Some(58.0)));
        assert!(under_floor(&scored(29, 21, 0), Some(59.0)));
        assert!(under_floor(&scored(8, 2, 3), Some(80.0)));
        assert!(!under_floor(&scored(8, 2, 3), Some(50.0)));
        assert!(!under_floor(&scored(0, 0, 0), Some(100.0)));
        assert!(!under_floor(&scored(8, 2, 3), None));
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent");
        }
        fs::write(path, text).expect("write");
    }

    #[test]
    fn record_writes_the_report_the_failing_run_and_one_history_line_and_keeps_a_hand_typed_run() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        write(&root.join("src/a.mjs"), "export const a = 1;\n");
        let mut row = Row::new();
        row.insert("id".to_owned(), "a-rule".to_owned());
        row.insert("covers".to_owned(), "src/a.mjs".to_owned());
        row.insert("command".to_owned(), "node check.mjs".to_owned());
        row.insert("red".to_owned(), "verify/red/a-rule.txt".to_owned());
        row.insert("level".to_owned(), "sampled".to_owned());
        let mut item = defect("killed", 3, "compare: < becomes <=");
        item.file = "src/a.mjs".to_owned();
        let mut measured = result(vec![item]);
        measured.id = "a-rule".to_owned();
        measured.files = vec!["src/a.mjs".to_owned()];
        let made = record(root, &row, &measured, false, None, Utc::now()).expect("record");
        assert_eq!(
            made.written,
            vec!["verify/mutation/a-rule.txt", "verify/red/a-rule.txt"]
        );
        let report = fs::read_to_string(root.join("verify/mutation/a-rule.txt")).expect("report");
        assert!(report.starts_with("$ node check.mjs\nmutate a-rule"));
        assert!(report.contains("\nevery defect\n"));
        let red = fs::read_to_string(root.join("verify/red/a-rule.txt")).expect("red");
        assert!(red.starts_with("# made by 100x verify mutate\n# command: node check.mjs\n"));
        assert!(red.contains("# exit: 1\n"));
        let history = fs::read_to_string(root.join("verify/history.tsv")).expect("history");
        assert!(
            history
                .trim()
                .lines()
                .last()
                .expect("line")
                .contains("mutate")
        );

        write(
            &root.join("verify/red/a-rule.txt"),
            "FAIL  a-rule. typed by hand\n",
        );
        let kept = record(root, &row, &measured, false, None, Utc::now()).expect("record");
        assert!(kept.kept);
        assert!(
            kept.red_note
                .contains("holds a failing run typed by hand and was kept")
        );
        let again = record(root, &row, &measured, true, None, Utc::now()).expect("record");
        assert!(!again.kept);
        assert!(
            fs::read_to_string(root.join("verify/red/a-rule.txt"))
                .expect("red")
                .starts_with("# made by 100x verify mutate\n")
        );
    }
}
