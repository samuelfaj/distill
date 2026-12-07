// Modified for Distill by Samuel Fajreldines, 2026.
//! The screen matrix behind `100x shots` (upstream `lib/matrix.mjs`).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::args::Parsed;
use crate::paths;
use crate::{CmdResult, Ctx, Fail, args};

use super::checks::{self, CheckOptions, Finding};
use super::recipe;
use super::sheet;
use super::{Browser, LaunchOptions, Page, find_browser};

const VIEWPORT_CAP_MS: u64 = 240_000;

fn viewport_timeout_ms() -> u64 {
    parse_viewport_timeout(std::env::var("X100_VIEWPORT_TIMEOUT_MS").ok().as_deref())
}

fn parse_viewport_timeout(value: Option<&str>) -> u64 {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .map_or(VIEWPORT_CAP_MS, |value| value as u64)
}

fn viewport_timeout_message(viewport: &Viewport, timeout_ms: u64) -> String {
    let seconds = (timeout_ms as f64 / 1000.0).round() as u64;
    format!(
        "the {} size took longer than {seconds} s and was stopped, because the page stopped answering",
        viewport.name
    )
}

/// Upstream writes a whole number without the trailing `.0`.
fn number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() <= i64::MAX as f64 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// The named screen sizes. `all` and `all-rotate` run every one of them.
pub const VIEWPORTS: &[(&str, u32, u32, f64)] = &[
    ("phone-se", 320, 568, 2.0),
    ("phone-small", 360, 640, 2.0),
    ("phone", 390, 844, 3.0),
    ("phone-large", 430, 932, 3.0),
    ("phone-landscape", 844, 390, 3.0),
    ("phone-small-landscape", 640, 360, 2.0),
    ("fold-narrow", 280, 653, 3.0),
    ("tablet", 820, 1180, 2.0),
    ("tablet-landscape", 1180, 820, 2.0),
    ("short-desktop", 1024, 600, 1.0),
    ("laptop", 1280, 720, 1.0),
    ("desktop", 1440, 900, 1.0),
    ("desktop-hd", 1920, 1080, 1.0),
    ("desktop-qhd", 2560, 1440, 1.0),
    ("ultrawide", 3440, 1440, 1.0),
];

/// Matrix names in the order the usage and errors list them.
pub const MATRIX_NAMES: &[&str] = &[
    "standard",
    "phone",
    "tablet",
    "desktop",
    "all",
    "all-rotate",
];

const STANDARD: &[&str] = &[
    "phone",
    "phone-small",
    "phone-landscape",
    "tablet",
    "desktop",
    "desktop-hd",
];
const PHONE: &[&str] = &[
    "phone-se",
    "phone-small",
    "phone",
    "phone-large",
    "phone-landscape",
    "phone-small-landscape",
];
const TABLET: &[&str] = &["tablet", "tablet-landscape"];
const DESKTOP: &[&str] = &[
    "short-desktop",
    "laptop",
    "desktop",
    "desktop-hd",
    "desktop-qhd",
    "ultrawide",
];

const DESKTOP_SIZES: &[&str] = &[
    "short-desktop",
    "laptop",
    "desktop",
    "desktop-hd",
    "desktop-qhd",
    "ultrawide",
];

/// The desktop sizes are never a touch screen. Any other size is touch when
/// its short side is 820 px or less.
pub fn is_touch(viewport: &Viewport) -> bool {
    !DESKTOP_SIZES.contains(&viewport.name.as_str()) && viewport.w.min(viewport.h) <= 820
}

#[derive(Debug, Clone, PartialEq)]
pub struct Viewport {
    pub name: String,
    pub w: u32,
    pub h: u32,
    pub dpr: f64,
}

fn named(name: &str) -> Viewport {
    let (_, w, h, dpr) = VIEWPORTS
        .iter()
        .find(|(known, _, _, _)| *known == name)
        .unwrap_or_else(|| panic!("matrix names a viewport that does not exist: {name}"));
    Viewport {
        name: name.to_owned(),
        w: *w,
        h: *h,
        dpr: *dpr,
    }
}

/// The viewports a matrix runs, in their matrix order.
pub fn viewports_for(matrix: &str) -> Result<Vec<Viewport>, Fail> {
    let names: Vec<&str> = match matrix {
        "standard" => STANDARD.to_vec(),
        "phone" => PHONE.to_vec(),
        "tablet" => TABLET.to_vec(),
        "desktop" => DESKTOP.to_vec(),
        "all" | "all-rotate" => VIEWPORTS.iter().map(|(name, _, _, _)| *name).collect(),
        _ => {
            return Err(Fail::new(format!(
                "Unknown matrix \"{matrix}\". Choose {}, or pass --viewports.",
                MATRIX_NAMES.join(", ")
            )));
        }
    };
    Ok(names.into_iter().map(named).collect())
}

/// `WIDTHxHEIGHT[@DPR]` comma lists become custom viewports.
pub fn parse_viewports(list: &str) -> Result<Vec<Viewport>, Fail> {
    let pattern =
        Regex::new(r"^([0-9]{2,5})x([0-9]{2,5})(?:@([0-9]+(?:\.[0-9]+)?))?$").expect("pattern");
    let mut viewports = Vec::new();
    for item in list
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let Some(captures) = pattern.captures(item) else {
            return Err(Fail::new(format!(
                "Bad viewport \"{item}\". Use WIDTHxHEIGHT or WIDTHxHEIGHT@DPR, for example 390x844@3."
            )));
        };
        let w = captures[1].parse::<u32>().unwrap_or(0);
        let h = captures[2].parse::<u32>().unwrap_or(0);
        let dpr = captures
            .get(3)
            .and_then(|value| value.as_str().parse::<f64>().ok())
            .unwrap_or(1.0);
        viewports.push(Viewport {
            name: "custom".to_owned(),
            w,
            h,
            dpr,
        });
    }
    Ok(viewports)
}

/// Resolves `path` against `cwd` and collapses `.` and `..` lexically, as
/// `path.resolve` does, without asking the filesystem.
fn resolve_path(cwd: &Path, path: &Path) -> PathBuf {
    use std::path::Component;
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                out.push(component);
            }
        }
    }
    out
}

/// `path.join(base, label)` then `path.resolve`: a label stays under `base`,
/// so `../x` cannot climb out and `/x` is read as a relative part, as Node does.
fn label_dir(base: &Path, label: &str) -> PathBuf {
    use std::path::Component;
    let mut out = base.to_path_buf();
    for component in Path::new(label).components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    out
}

/// A URL stays a URL, `localhost` gets `http://`, and a file or folder becomes
/// a `file:` URL.
pub fn resolve_target(target: &str, cwd: &Path) -> Result<String, Fail> {
    let scheme = Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").expect("pattern");
    if scheme.is_match(target) {
        return Ok(target.to_owned());
    }
    let local = Regex::new(r"^(localhost|127\.0\.0\.1|\[::1\])(:[0-9]+)?(/|$)").expect("pattern");
    if local.is_match(target) {
        return Ok(format!("http://{target}"));
    }
    let mut file = resolve_path(cwd, Path::new(target));
    if file.exists() && file.is_dir() {
        file = file.join("index.html");
    }
    if !file.exists() {
        return Err(Fail::new(format!(
            "{target} is not a URL and no such file exists."
        )));
    }
    Ok(file_url(&file))
}

fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::new();
    for byte in text.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
            );
        if unreserved {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// The steps to reach extra states: an inline JSON array or a file that holds one.
pub fn parse_steps(value: Option<&str>, cwd: &Path) -> Result<Vec<Value>, Fail> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(Vec::new());
    };
    let inline = value.trim_start().starts_with(['[', '{']);
    let text = if inline {
        value.to_owned()
    } else {
        let file = resolve_path(cwd, Path::new(value));
        if !file.exists() {
            return Err(Fail::new(format!(
                "Steps file {value} does not exist. Pass a JSON file or an inline JSON array."
            )));
        }
        // Node's readFileSync decodes invalid UTF-8 with U+FFFD instead of failing.
        String::from_utf8_lossy(&fs::read(file)?).into_owned()
    };
    let steps: Value = serde_json::from_str(&text)
        .map_err(|error| Fail::new(format!("Steps are not valid JSON. {error}")))?;
    let Value::Array(steps) = steps else {
        return Err(Fail::new(
            "Steps must be a JSON array of objects such as {\"click\":\"text=Start\"}.",
        ));
    };
    Ok(steps)
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").to_owned()
}

/// Cuts text to the `max` UTF-16 units upstream's `slice(0, max)` keeps,
/// without splitting a surrogate pair.
fn truncate(text: &str, max: usize) -> String {
    let mut kept = String::new();
    let mut units = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if units + width > max {
            if units < max {
                // Upstream's slice keeps half of a surrogate pair, which becomes U+FFFD here.
                kept.push('\u{FFFD}');
            }
            break;
        }
        kept.push(character);
        units += width;
    }
    kept
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for character in text.to_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            out.push(character);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "state".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn finding(check: &str, severity: &str, sel: &str, text: &str, detail: String) -> Finding {
    Finding {
        check: check.to_owned(),
        severity: severity.to_owned(),
        sel: sel.to_owned(),
        text: text.to_owned(),
        detail,
        rect: None,
        count: None,
    }
}

fn severity_order(severity: &str) -> u8 {
    match severity {
        "broken" => 0,
        "weak" => 1,
        _ => 2,
    }
}

struct Cut {
    height: u64,
    limit: u64,
}

struct Runner {
    id: String,
    viewport_name: String,
    width: u32,
    height: u32,
    dpr: f64,
    touch: bool,
    current_width: u32,
    taken: HashSet<String>,
    states: Vec<Value>,
}

impl Runner {
    fn unique(&mut self, name: &str) -> String {
        let mut candidate = name.to_owned();
        let mut number = 2;
        while self.taken.contains(&slug(&candidate)) {
            candidate = format!("{name}-{number}");
            number += 1;
        }
        self.taken.insert(slug(&candidate));
        candidate
    }

    fn snap(
        &mut self,
        page: &mut Page<'_>,
        options: &Options,
        texts: &mut Vec<String>,
        raw_name: &str,
        extra: Vec<Finding>,
        measure: bool,
    ) -> Result<(), Fail> {
        let state_name = self.unique(raw_name);
        let file = format!("{}__{}.png", self.id, slug(&state_name));
        let mut page_findings = Vec::new();
        let mut examined = json!({});
        let mut size = None;
        checks::settle_animations(page);
        if options.checks && measure {
            let report = checks::collect_checks(
                page,
                &CheckOptions {
                    touch: self.touch,
                    min_tap: if self.touch { 44.0 } else { 0.0 },
                    min_font: if self.touch { 12.0 } else { 11.0 },
                    device_width: self.current_width,
                },
            )?;
            for text in checks::collect_strings(page) {
                if !texts.contains(&text) {
                    texts.push(text);
                }
            }
            page_findings = report.findings;
            examined = report.examined;
            size = Some(json!({
                "w": report.viewport.w,
                "h": report.viewport.h,
                "dpr": number(report.viewport.dpr),
            }));
        }
        let events: Vec<Finding> = page
            .take_problems()
            .into_iter()
            .filter(|_| measure)
            .map(problem_finding)
            .collect();
        let cut = screenshot_to(
            page,
            &options.out_dir.join(&file),
            options.full_page,
            self.dpr,
            self.current_width,
        )?;
        let tall = cut.into_iter().map(|cut| {
            finding(
                "tallPage",
                "info",
                "",
                "",
                format!(
                    "the page is {} px tall and a picture holds at most {} device pixels, so the full-page shot stops at {} px. Scroll with --steps to shoot the rest",
                    cut.height, MAX_SHOT_PIXELS, cut.limit
                ),
            )
        });
        let mut findings = extra;
        findings.extend(events);
        findings.extend(page_findings);
        findings.extend(tall);
        findings.sort_by_key(|finding| severity_order(&finding.severity));
        let mut counts = (0u64, 0u64, 0u64);
        for finding in &findings {
            let count = finding.count.unwrap_or(1);
            match finding.severity.as_str() {
                "broken" => counts.0 += count,
                "weak" => counts.1 += count,
                _ => counts.2 += count,
            }
        }
        let mut state = Map::new();
        state.insert("name".to_owned(), Value::String(state_name));
        state.insert("shot".to_owned(), Value::String(file));
        state.insert(
            "counts".to_owned(),
            json!({"broken": counts.0, "weak": counts.1, "info": counts.2}),
        );
        state.insert(
            "findings".to_owned(),
            serde_json::to_value(findings).unwrap_or_else(|_| json!([])),
        );
        state.insert("examined".to_owned(), examined);
        if let Some(size) = size {
            state.insert("size".to_owned(), size);
        }
        self.states.push(Value::Object(state));
        Ok(())
    }

    fn record(mut self) -> Value {
        let mut record = Map::new();
        record.insert("id".to_owned(), Value::String(self.id));
        record.insert("name".to_owned(), Value::String(self.viewport_name));
        record.insert("width".to_owned(), Value::from(self.width));
        record.insert("height".to_owned(), Value::from(self.height));
        record.insert("dpr".to_owned(), number(self.dpr));
        record.insert("touch".to_owned(), Value::Bool(self.touch));
        record.insert(
            "states".to_owned(),
            Value::Array(std::mem::take(&mut self.states)),
        );
        Value::Object(record)
    }
}

fn problem_finding(problem: super::PageProblem) -> Finding {
    let detail = match problem.kind {
        "console" => format!("console.error. {}", truncate(&problem.text, 240)),
        "pageerror" => format!("pageerror. {}", truncate(&problem.text, 240)),
        "http" => match problem.text.split_once(' ') {
            Some((status, url)) => format!("http {status}. {url}"),
            None => format!("http. {}", problem.text),
        },
        other => format!("{other}. {}", problem.text),
    };
    finding("console", "broken", "", "", detail)
}

const MAX_SHOT_PIXELS: u64 = 16_000;
const NO_CAPTURE: &str = "Unable to capture screenshot";

fn screenshot_to(
    page: &mut Page<'_>,
    file: &Path,
    full_page: bool,
    dpr: f64,
    viewport_width: u32,
) -> Result<Option<Cut>, Fail> {
    let mut attempt = 1;
    loop {
        match page.screenshot(full_page) {
            Ok(bytes) => {
                fs::write(file, bytes)?;
                return Ok(None);
            }
            Err(error) => {
                if !full_page || !error.message.contains(NO_CAPTURE) {
                    return Err(error);
                }
                if attempt >= 2 {
                    break;
                }
                attempt += 1;
                page.sleep(Duration::from_millis(500))?;
            }
        }
    }
    let height = page
        .evaluate("document.documentElement.scrollHeight")?
        .as_f64()
        .unwrap_or(0.0);
    let limit = (MAX_SHOT_PIXELS as f64 / dpr).floor();
    // The clip uses the viewport's width, as upstream reads `page.viewportSize()`;
    // a scrollbar or a page wider than the window must not change the picture.
    let width = f64::from(viewport_width);
    let bytes = page.screenshot_clip(width, height.min(limit))?;
    fs::write(file, bytes)?;
    Ok(Some(Cut {
        height: height as u64,
        limit: limit as u64,
    }))
}

/// The base URL with `/` after an authority that has no path.
fn base_with_path(base: &str) -> String {
    let Some(scheme_end) = base.find("://") else {
        return base.to_owned();
    };
    let after = &base[scheme_end + 3..];
    if after.contains('/') {
        return base.to_owned();
    }
    let at = after.find(['?', '#']).unwrap_or(after.len());
    let (authority, rest) = after.split_at(at);
    format!("{}://{authority}/{rest}", &base[..scheme_end])
}

fn resolve_url(base: &str, reference: &str) -> String {
    let scheme = Regex::new(r"(?i)^[a-z][a-z0-9+.-]*:").expect("pattern");
    if scheme.is_match(reference) {
        return reference.to_owned();
    }
    if let Some(rest) = reference.strip_prefix("//") {
        let prefix = base.find(':').map(|at| &base[..at]).unwrap_or("http");
        return format!("{prefix}://{rest}");
    }
    if let Some(rest) = reference.strip_prefix('#') {
        let base = base_with_path(base.split('#').next().unwrap_or(base));
        return format!("{base}#{rest}");
    }
    if let Some(rest) = reference.strip_prefix('?') {
        let base = base_with_path(base.split('#').next().unwrap_or(base));
        let path = base.split('?').next().unwrap_or(&base);
        return format!("{path}?{rest}");
    }
    if reference.is_empty() {
        return base.split('#').next().unwrap_or(base).to_owned();
    }
    let base = base.split('#').next().unwrap_or(base);
    let base = base.split('?').next().unwrap_or(base);
    if reference.starts_with('/')
        && let Some(scheme_end) = base.find("://")
    {
        let after = &base[scheme_end + 3..];
        let authority_end = after.find('/').unwrap_or(after.len());
        return format!("{}{}", &base[..scheme_end + 3 + authority_end], reference);
    }
    let base = base_with_path(base);
    let directory = base.rfind('/').map_or("", |at| &base[..=at]);
    // `new URL` keeps the query and fragment of the reference verbatim; only
    // the path is resolved and normalized.
    let suffix_at = reference.find(['?', '#']).unwrap_or(reference.len());
    let (path, suffix) = reference.split_at(suffix_at);
    let path = normalize_url(&format!("{directory}{path}"));
    format!("{path}{suffix}")
}

fn normalize_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_owned();
    };
    let after = &url[scheme_end + 3..];
    let Some(authority_end) = after.find('/') else {
        return url.to_owned();
    };
    let prefix = &url[..scheme_end + 3 + authority_end];
    let path = &after[authority_end + 1..];
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut out = format!("{prefix}/{}", parts.join("/"));
    // `new URL` keeps a trailing slash when the path or its last segment is
    // `.` or `..`: the reference names a directory, not its parent.
    let names_a_directory = matches!(path.rsplit('/').next(), Some("." | ".."));
    if (path.ends_with('/') || names_a_directory) && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// `String(value)`, which every step argument goes through upstream.
fn value_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => js_number_text(number.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => value_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn js_number_text(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            "-Infinity".to_owned()
        } else {
            "Infinity".to_owned()
        }
    } else if value == 0.0 {
        "0".to_owned()
    } else if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

fn fill_text(slot: Option<&Value>) -> String {
    slot.map(value_string)
        .unwrap_or_else(|| "undefined".to_owned())
}

fn number_value(value: &Value) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .unwrap_or(0.0)
}

/// The width and height of a `viewport` step. A part that is missing or not a
/// number fails the step, as the rejected Playwright call does upstream.
fn resize_size(spec: &str) -> Result<(u32, u32), Fail> {
    let mut parts = spec.split('x');
    let mut part = || {
        parts
            .next()
            .and_then(|part| part.trim().parse::<u32>().ok())
    };
    let (Some(width), Some(height)) = (part(), part()) else {
        return Err(Fail::new(format!(
            "viewport step \"{spec}\" is not WIDTHxHEIGHT, for example 390x844"
        )));
    };
    Ok((width, height))
}

fn run_step(
    page: &mut Page<'_>,
    step: &Value,
    target: &str,
    timeout_ms: u64,
    touch: bool,
    current_width: &mut u32,
) -> Result<Option<String>, Fail> {
    // `Object.keys(null)` throws before the switch, as upstream's `runStep` does.
    if step.is_null() {
        return Err(Fail::new("Cannot convert undefined or null to object"));
    }
    let Some((key, value)) = recipe::first_entry(step) else {
        return Err(Fail::new("unknown step \"undefined\""));
    };
    match key.as_str() {
        "goto" => {
            page.goto(&resolve_url(target, &value_string(&value)), timeout_ms)?;
        }
        "click" => page.click(&value_string(&value))?,
        "tap" => {
            if touch {
                page.tap(&value_string(&value))?;
            } else {
                page.click(&value_string(&value))?;
            }
        }
        "dblclick" => page.dblclick(&value_string(&value))?,
        "hover" => page.hover(&value_string(&value))?,
        "fill" => {
            let pair = value
                .as_array()
                .ok_or_else(|| Fail::new("fill takes a selector and a value"))?;
            let selector = pair.first().map(value_string).unwrap_or_default();
            let text = fill_text(pair.get(1));
            page.fill(&selector, &text)?;
        }
        "press" => page.press(&value_string(&value))?,
        "type" => page.type_text(&value_string(&value), 20)?,
        "wait" => page.sleep(Duration::from_millis(number_value(&value).max(0.0) as u64))?,
        "waitFor" => {
            let selector = value_string(&value);
            if !page.wait_for_selector(&selector, 8000) {
                return Err(Fail::new(format!(
                    "timeout 8000 ms waiting for the selector {selector}"
                )));
            }
        }
        "scroll" => page.scroll(&value)?,
        "eval" => {
            page.evaluate(&value_string(&value))?;
        }
        "viewport" => {
            let (width, height) = resize_size(&value_string(&value))?;
            page.resize(width, height)?;
            page.sleep(Duration::from_millis(400))?;
            *current_width = width;
        }
        "shot" => return Ok(Some(value_string(&value))),
        other => return Err(Fail::new(format!("unknown step \"{other}\""))),
    }
    Ok(None)
}

fn run_viewport(
    browser: &mut Browser,
    viewport: &Viewport,
    options: &Options,
    texts: &mut Vec<String>,
    deadline: Instant,
) -> Result<Value, Fail> {
    let touch = is_touch(viewport);
    let mut page = browser.new_page()?;
    page.set_deadline(deadline);
    page.set_viewport(viewport.w, viewport.h, viewport.dpr, touch, touch)?;
    if let Some(script) = &options.init_script {
        page.add_init_script(script)?;
    }
    let mut runner = Runner {
        id: format!(
            "{}-{}x{}-{}x",
            viewport.name, viewport.w, viewport.h, viewport.dpr
        ),
        viewport_name: viewport.name.clone(),
        width: viewport.w,
        height: viewport.h,
        dpr: viewport.dpr,
        touch,
        current_width: viewport.w,
        taken: HashSet::new(),
        states: Vec::new(),
    };
    if let Err(error) = page.goto(&options.target, options.timeout_ms) {
        let prefix = format!("could not open {}: ", options.target);
        let message = error
            .message
            .strip_prefix(&prefix)
            .unwrap_or(&error.message);
        runner.snap(
            &mut page,
            options,
            texts,
            "initial",
            vec![finding(
                "navigation",
                "broken",
                "",
                "",
                format!("could not open {}. {}", options.target, first_line(message)),
            )],
            false,
        )?;
        return Ok(runner.record());
    }
    if let Some(wait) = &options.wait_for {
        if wait.chars().all(|character| character.is_ascii_digit()) {
            if let Ok(ms) = wait.parse::<u64>() {
                page.sleep(Duration::from_millis(ms))?;
            }
        } else {
            let _ = page.wait_for_selector(wait, 8000);
        }
    }
    page.sleep(Duration::from_millis(options.settle_ms))?;
    if page.deadline_passed() {
        return Err(Fail::new(super::cdp::VIEWPORT_STOPPED));
    }
    runner.snap(&mut page, options, texts, "initial", Vec::new(), true)?;
    for (index, step) in options.steps.iter().enumerate() {
        if page.deadline_passed() {
            return Err(Fail::new(super::cdp::VIEWPORT_STOPPED));
        }
        let outcome = (|| -> Result<(), Fail> {
            if let Some(shot) = run_step(
                &mut page,
                step,
                &options.target,
                options.timeout_ms,
                touch,
                &mut runner.current_width,
            )? && !shot.is_empty()
            {
                page.sleep(Duration::from_millis(options.settle_ms / 2))?;
                runner.snap(&mut page, options, texts, &shot, Vec::new(), true)?;
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            if error.message == super::cdp::VIEWPORT_STOPPED {
                return Err(error);
            }
            let label = recipe::step_label(step);
            runner.snap(
                &mut page,
                options,
                texts,
                &format!("step-{}-failed", index + 1),
                vec![finding(
                    "stepFailed",
                    "broken",
                    "",
                    "",
                    format!("step {label} failed. {}", first_line(&error.message)),
                )],
                true,
            )?;
            break;
        }
        if page.deadline_passed() {
            return Err(Fail::new(super::cdp::VIEWPORT_STOPPED));
        }
    }
    if options.resize_test {
        page.resize(viewport.h, viewport.w)?;
        page.sleep(Duration::from_millis(500))?;
        runner.current_width = viewport.h;
        runner.snap(
            &mut page,
            options,
            texts,
            &format!("rotated-{}x{}", viewport.h, viewport.w),
            Vec::new(),
            true,
        )?;
    }
    Ok(runner.record())
}

fn failed_viewport(viewport: &Viewport, error: &Fail) -> Value {
    let id = format!(
        "{}-{}x{}-{}x",
        viewport.name, viewport.w, viewport.h, viewport.dpr
    );
    let finding = finding(
        "viewportFailed",
        "broken",
        "",
        "",
        format!(
            "this viewport could not be checked. {}",
            first_line(&error.message)
        ),
    );
    json!({
        "id": id,
        "name": viewport.name,
        "width": viewport.w,
        "height": viewport.h,
        "dpr": number(viewport.dpr),
        "touch": is_touch(viewport),
        "states": [{
            "name": "failed",
            "shot": null,
            "counts": {"broken": 1, "weak": 0, "info": 0},
            "findings": [finding],
            "examined": {}
        }]
    })
}

fn summarize(viewports: &[Value]) -> Value {
    let mut totals = (0u64, 0u64, 0u64);
    let mut by_check: Vec<(String, u64)> = Vec::new();
    let mut examined = 0i64;
    let mut states = 0i64;
    for viewport in viewports {
        for state in viewport["states"].as_array().into_iter().flatten() {
            states += 1;
            examined += state["examined"]["elements"].as_i64().unwrap_or(0);
            for finding in state["findings"].as_array().into_iter().flatten() {
                let count = finding["count"].as_u64().unwrap_or(1);
                match finding["severity"].as_str().unwrap_or("info") {
                    "broken" => totals.0 += count,
                    "weak" => totals.1 += count,
                    _ => totals.2 += count,
                }
                let key = format!(
                    "{}:{}",
                    finding["severity"].as_str().unwrap_or("info"),
                    finding["check"].as_str().unwrap_or_default()
                );
                match by_check.iter_mut().find(|(known, _)| *known == key) {
                    Some((_, total)) => *total += count,
                    None => by_check.push((key, count)),
                }
            }
        }
    }
    let mut map = Map::new();
    map.insert(
        "totals".to_owned(),
        json!({"broken": totals.0, "weak": totals.1, "info": totals.2}),
    );
    map.insert(
        "byCheck".to_owned(),
        Value::Object(
            by_check
                .into_iter()
                .map(|(key, count)| (key, Value::from(count)))
                .collect(),
        ),
    );
    map.insert("states".to_owned(), Value::from(states));
    map.insert("examined".to_owned(), Value::from(examined));
    Value::Object(map)
}

fn file_hint(target: &str, viewports: &[Value]) -> Option<String> {
    if !target.starts_with("file:") {
        return None;
    }
    let blocked = viewports.iter().any(|viewport| {
        viewport["states"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|state| {
                state["findings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|finding| {
                        finding["detail"]
                            .as_str()
                            .is_some_and(|detail| detail.contains("from origin 'null'"))
                    })
            })
    });
    blocked.then(|| "The page was opened from a file, and a browser does not let a file load its own scripts, fonts or data. Serve the folder (the project's own dev server, or `python3 -m http.server` inside it) and shoot that address.".to_owned())
}

fn markdown(result: &Value) -> String {
    let target = result["target"].as_str().unwrap_or_default();
    let matrix = result["matrix"].as_str().unwrap_or_default();
    let started = result["startedAt"].as_str().unwrap_or_default();
    let summary = &result["summary"];
    let totals = &summary["totals"];
    let viewports = result["viewports"].as_array().cloned().unwrap_or_default();
    let mut lines = vec![
        "# Resolution matrix".to_owned(),
        String::new(),
        format!("Target {target}. Matrix {matrix}. {started}."),
        format!(
            "Totals. broken {}, weak {}, info {}. Looked at {} elements over {} states in {} viewports.",
            totals["broken"].as_u64().unwrap_or(0),
            totals["weak"].as_u64().unwrap_or(0),
            totals["info"].as_u64().unwrap_or(0),
            summary["examined"].as_u64().unwrap_or(0),
            summary["states"].as_u64().unwrap_or(0),
            viewports.len()
        ),
    ];
    if let Some(hint) = result["hint"].as_str() {
        lines.push(String::new());
        lines.push(format!("Note. {hint}"));
    }
    lines.push(String::new());
    lines.push("| Viewport | State | Broken | Weak | Info | Screenshot |".to_owned());
    lines.push("|---|---|---|---|---|---|".to_owned());
    for viewport in &viewports {
        for state in viewport["states"].as_array().into_iter().flatten() {
            lines.push(format!(
                "| {} | {} | {} | {} | {} | {} |",
                viewport["id"].as_str().unwrap_or_default(),
                state["name"].as_str().unwrap_or_default(),
                state["counts"]["broken"].as_u64().unwrap_or(0),
                state["counts"]["weak"].as_u64().unwrap_or(0),
                state["counts"]["info"].as_u64().unwrap_or(0),
                state["shot"].as_str().unwrap_or("none"),
            ));
        }
    }
    for severity in ["broken", "weak", "info"] {
        let mut rows = Vec::new();
        let mut elements = 0u64;
        for viewport in &viewports {
            for state in viewport["states"].as_array().into_iter().flatten() {
                for finding in state["findings"].as_array().into_iter().flatten() {
                    if finding["severity"].as_str() != Some(severity) {
                        continue;
                    }
                    elements += finding["count"].as_u64().unwrap_or(1);
                    let sel = finding["sel"].as_str().unwrap_or_default();
                    let text = finding["text"].as_str().unwrap_or_default();
                    rows.push(format!(
                        "- {} / {} / {}{}{}. {}",
                        viewport["id"].as_str().unwrap_or_default(),
                        state["name"].as_str().unwrap_or_default(),
                        finding["check"].as_str().unwrap_or_default(),
                        if sel.is_empty() {
                            String::new()
                        } else {
                            format!(" / `{sel}`")
                        },
                        if text.is_empty() {
                            String::new()
                        } else {
                            format!(" \"{text}\"")
                        },
                        finding["detail"].as_str().unwrap_or_default(),
                    ));
                }
            }
        }
        lines.push(String::new());
        lines.push(format!(
            "## {}{} ({elements})",
            severity
                .chars()
                .next()
                .map(|character| character.to_ascii_uppercase())
                .unwrap_or_default(),
            &severity[1..]
        ));
        lines.push(String::new());
        if rows.is_empty() {
            lines.push("None.".to_owned());
        } else {
            lines.extend(rows.iter().take(80).cloned());
            if rows.len() > 80 {
                lines.push(format!("- {} more in matrix.json", rows.len() - 80));
            }
        }
    }
    let mut by_check = std::collections::BTreeMap::new();
    for (key, count) in summary["byCheck"].as_object().into_iter().flatten() {
        by_check.insert(key.clone(), count.as_u64().unwrap_or(0));
    }
    lines.push(String::new());
    lines.push("## By check".to_owned());
    lines.push(String::new());
    for (key, count) in by_check {
        lines.push(format!("- {} {count}", key.replacen(':', " ", 1)));
    }
    lines.extend(recipe::recipe_lines(result.get("recipe")));
    format!("{}\n", lines.join("\n"))
}

/// The options `100x shots` hands to the matrix.
pub struct Options {
    pub out_dir: PathBuf,
    pub target: String,
    pub matrix_name: String,
    pub viewports: Vec<Viewport>,
    pub steps: Vec<Value>,
    pub init_script: Option<String>,
    pub init_script_file: Option<String>,
    pub wait_for: Option<String>,
    pub resize_test: bool,
    pub full_page: bool,
    pub checks: bool,
    pub sound: bool,
    pub settle_ms: u64,
    pub timeout_ms: u64,
    pub viewport_timeout_ms: u64,
}

fn seconds_text(ms: u64) -> String {
    let text = format!("{:.20}", ms as f64 / 1000.0);
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let first = fraction.chars().next().and_then(|c| c.to_digit(10));
    let second = fraction.chars().nth(1).and_then(|c| c.to_digit(10));
    match (first, second) {
        (Some(first), Some(second)) if second >= 5 => {
            let whole: u64 = whole.parse().unwrap_or(0);
            let tenths = whole * 10 + u64::from(first) + 1;
            format!("{}.{}", tenths / 10, tenths % 10)
        }
        (Some(first), _) => format!("{whole}.{first}"),
        _ => format!("{whole}.0"),
    }
}

fn render_sheet_png(browser: &mut Browser, out_dir: &Path) -> Result<(), Fail> {
    let mut page = browser.new_page()?;
    page.set_viewport(1600, 900, 1.0, false, false)?;
    page.goto(&file_url(&out_dir.join("contact-sheet.html")), 20_000)?;
    let _ = page.evaluate(
        "Promise.all([...document.images].map((img) => { img.loading = 'eager'; return img.decode().catch(() => {}); }))",
    );
    let bytes = page.screenshot(true)?;
    fs::write(out_dir.join("contact-sheet.png"), bytes)?;
    Ok(())
}

/// Relaunches whenever the browser is gone, before every viewport, as
/// upstream's `if (!browser.isConnected()) browser = await launch()`.
/// After an interrupt killed the browser, a relaunch would orphan a browser
/// that the already-finished cleanup will never reach.
fn relaunch_needed(connected: bool) -> bool {
    !super::cdp::interrupted() && !connected
}

fn ensure_browser(browser: &mut Browser, path: &Path, launch: &LaunchOptions) -> Result<(), Fail> {
    if relaunch_needed(browser.is_connected()) {
        *browser = Browser::launch(path, launch)?;
    }
    Ok(())
}

fn run_viewports(
    browser: &mut Browser,
    path: &Path,
    launch: &LaunchOptions,
    options: &Options,
    texts: &mut Vec<String>,
) -> Result<Vec<Value>, Fail> {
    let mut viewports = Vec::new();
    for viewport in &options.viewports {
        ensure_browser(browser, path, launch)?;
        let deadline = Instant::now() + Duration::from_millis(options.viewport_timeout_ms);
        let record = match run_viewport(browser, viewport, options, texts, deadline) {
            Ok(record) => record,
            Err(error) => {
                let error = if error.message == super::cdp::VIEWPORT_STOPPED
                    || Instant::now() >= deadline
                {
                    Fail::new(viewport_timeout_message(
                        viewport,
                        options.viewport_timeout_ms,
                    ))
                } else {
                    error
                };
                failed_viewport(viewport, &error)
            }
        };
        viewports.push(record);
    }
    Ok(viewports)
}

/// Runs every viewport, writes the artifacts and returns the result object in
/// the upstream `matrix.json` shape.
pub fn run_matrix(
    options: &Options,
    global: &Path,
    started_at: DateTime<Utc>,
) -> Result<Value, Fail> {
    let Some(path) = find_browser() else {
        return Err(Fail::new(format!(
            "not available\n{}",
            super::BROWSER_CHOICES
        )));
    };
    fs::create_dir_all(&options.out_dir)?;
    let started = Instant::now();
    let launch = LaunchOptions {
        sound: options.sound,
    };
    let mut browser = Browser::launch(&path, &launch)?;
    let recipe = recipe::shots_recipe(
        &options.steps,
        options.init_script.as_deref(),
        options.init_script_file.as_deref(),
        options.wait_for.as_deref(),
    );
    let mut texts = Vec::new();
    let viewports = run_viewports(&mut browser, &path, &launch, options, &mut texts)?;
    ensure_browser(&mut browser, &path, &launch)?;
    let sheet_source = json!({
        "target": options.target,
        "viewports": viewports,
    });
    fs::write(
        options.out_dir.join("contact-sheet.html"),
        sheet::contact_sheet(&sheet_source),
    )?;
    let _ = render_sheet_png(&mut browser, &options.out_dir);
    let summary = summarize(&viewports);
    let hint = file_hint(&options.target, &viewports);

    let mut result = Map::new();
    result.insert("tool".to_owned(), Value::from("100x shots"));
    result.insert("target".to_owned(), Value::from(options.target.clone()));
    result.insert(
        "matrix".to_owned(),
        Value::from(options.matrix_name.clone()),
    );
    result.insert(
        "startedAt".to_owned(),
        Value::from(started_at.to_rfc3339_opts(SecondsFormat::Millis, true)),
    );
    if let Some(recipe) = recipe {
        result.insert("recipe".to_owned(), recipe);
    }
    result.insert("viewports".to_owned(), Value::Array(viewports));
    result.insert(
        "durationMs".to_owned(),
        Value::from(started.elapsed().as_millis() as u64),
    );
    result.insert("summary".to_owned(), summary);
    result.insert("hint".to_owned(), hint.map_or(Value::Null, Value::String));
    if !texts.is_empty() {
        fs::write(
            options.out_dir.join("texts.txt"),
            format!("{}\n", texts.join("\n")),
        )?;
        result.insert("strings".to_owned(), Value::from(texts.len()));
    }
    let matrix_file = options.out_dir.join("matrix.json");
    let result = Value::Object(result);
    crate::jsonfile::write(&matrix_file, &result)?;
    crate::seal::seal_file(global, &matrix_file)?;
    fs::write(options.out_dir.join("matrix.md"), markdown(&result))?;
    Ok(result)
}

const OPTIONS: &[args::Opt] = &[
    ("label", true),
    ("out", true),
    ("matrix", true),
    ("viewports", true),
    ("steps", true),
    ("init-script", true),
    ("wait", true),
    ("resize-test", false),
    ("full-page", false),
    ("no-checks", false),
    ("sound", false),
    ("fail-on-broken", false),
    ("json", false),
];

fn not_opened(result: &Value) -> bool {
    result["viewports"].as_array().is_some_and(|viewports| {
        !viewports.is_empty()
            && viewports.iter().all(|viewport| {
                viewport["states"].as_array().is_some_and(|states| {
                    !states.is_empty()
                        && states.iter().all(|state| {
                            state["findings"].as_array().is_some_and(|findings| {
                                findings
                                    .iter()
                                    .any(|finding| finding["check"] == "navigation")
                            })
                        })
                })
            })
    })
}

/// The viewports, steps and init script the command line asks for. An empty
/// option value is absent, as an empty string is in the Node options.
struct Selection {
    matrix_name: String,
    viewports: Vec<Viewport>,
    steps: Vec<Value>,
    init_script: Option<String>,
    init_script_file: Option<String>,
}

fn read_selection(parsed: &Parsed, cwd: &Path, root: Option<&Path>) -> Result<Selection, Fail> {
    let viewports_arg = parsed
        .value("viewports")
        .filter(|value: &&str| !value.is_empty());
    let matrix_name = if viewports_arg.is_some() {
        "custom".to_owned()
    } else {
        parsed.value("matrix").unwrap_or("standard").to_owned()
    };
    let viewports = match viewports_arg {
        Some(list) => {
            let viewports = parse_viewports(list)?;
            if viewports.is_empty() {
                return Err(Fail::new(
                    "No viewports. Pass at least one WIDTHxHEIGHT pair to --viewports, for example 390x844@3.",
                ));
            }
            viewports
        }
        None => viewports_for(&matrix_name)?,
    };
    let steps = parse_steps(parsed.value("steps"), cwd)?;
    let init_arg = parsed
        .value("init-script")
        .filter(|value: &&str| !value.is_empty());
    let init_script = match init_arg {
        Some(file) => Some(String::from_utf8_lossy(&fs::read(cwd.join(file))?).into_owned()),
        None => None,
    };
    let init_script_file = init_arg.map(|file| {
        let base = root.unwrap_or(cwd);
        paths::relative_lexical(base, &cwd.join(file))
    });
    Ok(Selection {
        matrix_name,
        viewports,
        steps,
        init_script,
        init_script_file,
    })
}

/// The `100x shots` command body.
pub fn run_command(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(argv, OPTIONS, true)?;
    let Some(target) = parsed.positionals.first() else {
        return Err(Fail::new(
            "Usage: 100x shots <url|file|folder> [options]. Run `100x help shots`.",
        ));
    };
    let root = paths::find_project_root(&ctx.cwd, &ctx.global);
    let base = match &root {
        Some(root) => root.join(paths::PROJECT_DIR).join("shots"),
        None => ctx.cwd.join("100x-shots"),
    };
    let out_dir = match parsed.value("out") {
        Some(out) => resolve_path(&ctx.cwd, Path::new(out)),
        None => label_dir(&base, parsed.value("label").unwrap_or("run")),
    };
    // Upstream resolves the target before it reads the viewports and steps.
    let target_url = resolve_target(target, &ctx.cwd)?;
    let selection = read_selection(&parsed, &ctx.cwd, root.as_deref())?;
    let matrix_name = selection.matrix_name;
    let resize_test = parsed.flag("resize-test") || matrix_name == "all-rotate";
    let wait_for = parsed.value("wait").map(str::to_owned);
    let options = Options {
        out_dir: out_dir.clone(),
        target: target_url,
        matrix_name,
        viewports: selection.viewports,
        steps: selection.steps,
        init_script: selection.init_script,
        init_script_file: selection.init_script_file,
        wait_for,
        resize_test,
        full_page: parsed.flag("full-page"),
        checks: !parsed.flag("no-checks"),
        sound: parsed.flag("sound"),
        settle_ms: 600,
        timeout_ms: 20_000,
        viewport_timeout_ms: viewport_timeout_ms(),
    };
    let result = run_matrix(&options, &ctx.global, Utc::now())?;
    let not_opened = not_opened(&result);
    let exit_code = i32::from(not_opened);
    if parsed.flag("json") {
        ctx.say(serde_json::to_string_pretty(&result).unwrap_or_default());
    } else {
        if not_opened {
            let detail = result["viewports"][0]["states"][0]["findings"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|finding| finding["check"] == "navigation")
                .and_then(|finding| finding["detail"].as_str())
                .unwrap_or_default();
            ctx.say(format!(
                "NOT OPENED at any size. {detail}. Nothing was measured. Start the app or check the address, then shoot again."
            ));
        }
        let viewports = result["viewports"].as_array().cloned().unwrap_or_default();
        let summary = &result["summary"];
        let totals = &summary["totals"];
        ctx.say(format!(
            "shots {} viewports, {} states, {} elements looked at. {}s",
            viewports.len(),
            summary["states"].as_u64().unwrap_or(0),
            summary["examined"].as_u64().unwrap_or(0),
            seconds_text(result["durationMs"].as_u64().unwrap_or(0))
        ));
        ctx.say(format!(
            "broken {}  weak {}  info {}",
            totals["broken"].as_u64().unwrap_or(0),
            totals["weak"].as_u64().unwrap_or(0),
            totals["info"].as_u64().unwrap_or(0)
        ));
        let mut shown = 0u64;
        for viewport in &viewports {
            for state in viewport["states"].as_array().into_iter().flatten() {
                for finding in state["findings"].as_array().into_iter().flatten() {
                    if finding["severity"].as_str() != Some("broken") {
                        continue;
                    }
                    if shown < 12 {
                        let sel = finding["sel"].as_str().unwrap_or_default();
                        ctx.say(format!(
                            "  BROKEN {:<12} {} {}{}. {}",
                            finding["check"].as_str().unwrap_or_default(),
                            viewport["id"].as_str().unwrap_or_default(),
                            state["name"].as_str().unwrap_or_default(),
                            if sel.is_empty() {
                                String::new()
                            } else {
                                format!(" {sel}")
                            },
                            finding["detail"].as_str().unwrap_or_default()
                        ));
                    }
                    shown += 1;
                }
            }
        }
        if totals["broken"].as_u64().unwrap_or(0) > shown {
            ctx.say(format!(
                "  {} more broken in matrix.md",
                totals["broken"].as_u64().unwrap_or(0) - shown
            ));
        }
        if let Some(hint) = result["hint"].as_str() {
            ctx.say(format!("  {hint}"));
        }
        ctx.say(format!("report {}", out_dir.join("matrix.md").display()));
        if let Some(strings) = result["strings"].as_u64() {
            ctx.say(format!(
                "texts  {} ({strings} strings the page showed, one per line). Lint the copy with 100x text lint <that file> --profile ui",
                out_dir.join("texts.txt").display()
            ));
        }
        ctx.say(format!(
            "sheet  {} (open the contact-sheet.png beside it to see every shot in one image)",
            out_dir.join("contact-sheet.html").display()
        ));
    }
    if parsed.flag("fail-on-broken")
        && result["summary"]["totals"]["broken"].as_u64().unwrap_or(0) > 0
    {
        return Ok(1);
    }
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_numbers_are_written_without_a_trailing_decimal() {
        assert_eq!(number(3.0).to_string(), "3");
        assert_eq!(number(2.5).to_string(), "2.5");
        assert_eq!(number(1.0), json!(1));
    }

    #[test]
    fn a_step_value_is_written_the_way_js_string_does() {
        assert_eq!(value_string(&json!(["a", 1.0, 2])), "a,1,2");
        assert_eq!(value_string(&json!({"a": 1})), "[object Object]");
        assert_eq!(value_string(&json!(1.0)), "1");
        assert_eq!(value_string(&json!(2.5)), "2.5");
        assert_eq!(value_string(&json!(null)), "null");
        assert_eq!(value_string(&json!(true)), "true");
        assert_eq!(value_string(&json!([[1, 2], null, 3])), "1,2,,3");
    }

    #[test]
    fn a_fill_with_no_value_types_the_word_undefined() {
        assert_eq!(fill_text(None), "undefined");
        assert_eq!(fill_text(Some(&json!("hello"))), "hello");
    }

    #[test]
    fn the_viewport_cap_reads_the_environment_and_defaults_to_240_seconds() {
        assert_eq!(parse_viewport_timeout(None), 240_000);
        assert_eq!(parse_viewport_timeout(Some("1500")), 1500);
        assert_eq!(parse_viewport_timeout(Some("0")), 240_000);
        assert_eq!(parse_viewport_timeout(Some("nope")), 240_000);
        let viewport = named("phone");
        assert_eq!(
            viewport_timeout_message(&viewport, 240_000),
            "the phone size took longer than 240 s and was stopped, because the page stopped answering"
        );
    }

    #[test]
    fn a_step_wait_past_the_viewport_deadline_stops_the_viewport_quickly() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the deadline test did not run");
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let page = temp.path().join("index.html");
        fs::write(&page, "<h1>hi</h1>").expect("page");
        let out = temp.path().join("shots");
        fs::create_dir_all(&out).expect("out");
        let launch = LaunchOptions { sound: false };
        let mut browser = Browser::launch(&path, &launch).expect("launch");
        let options = Options {
            out_dir: out,
            target: file_url(&page),
            matrix_name: "custom".to_owned(),
            viewports: parse_viewports("390x844").expect("viewport"),
            steps: vec![json!({"wait": 99999999})],
            init_script: None,
            init_script_file: None,
            wait_for: None,
            resize_test: false,
            full_page: false,
            checks: true,
            sound: false,
            settle_ms: 600,
            timeout_ms: 20_000,
            viewport_timeout_ms: 3_000,
        };
        let mut texts = Vec::new();
        let started = Instant::now();
        let viewports = run_viewports(&mut browser, &path, &launch, &options, &mut texts)
            .expect("run the viewports");
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
        let state = &viewports[0]["states"][0];
        assert_eq!(state["name"], "failed", "{state}");
        assert!(
            state["findings"][0]["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("took longer"),
            "{state}"
        );
    }

    #[test]
    fn a_failed_shot_keeps_the_earlier_states_and_names_the_step() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the failed-shot test did not run");
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let page = temp.path().join("index.html");
        fs::write(&page, "<h1>hi</h1>").expect("page");
        let out = temp.path().join("shots");
        fs::create_dir_all(&out).expect("out");
        // A folder takes the second state's file name, so writing its screenshot fails.
        fs::create_dir_all(out.join("custom-390x844-1x__second.png")).expect("blocking folder");
        let launch = LaunchOptions { sound: false };
        let mut browser = Browser::launch(&path, &launch).expect("launch");
        let options = Options {
            out_dir: out,
            target: file_url(&page),
            matrix_name: "custom".to_owned(),
            viewports: parse_viewports("390x844").expect("viewport"),
            steps: vec![json!({"shot": "second"})],
            init_script: None,
            init_script_file: None,
            wait_for: None,
            resize_test: false,
            full_page: false,
            checks: true,
            sound: false,
            settle_ms: 600,
            timeout_ms: 20_000,
            viewport_timeout_ms: 240_000,
        };
        let mut texts = Vec::new();
        let viewports =
            run_viewports(&mut browser, &path, &launch, &options, &mut texts).expect("run");
        let states = viewports[0]["states"].as_array().expect("states");
        assert_eq!(states.len(), 2, "{states:?}");
        assert_eq!(states[0]["name"], "initial");
        assert_eq!(states[1]["name"], "step-1-failed");
        assert!(
            states[1]["findings"][0]["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("step {\"shot\":\"second\"} failed."),
            "{}",
            states[1]
        );
    }

    #[test]
    fn an_empty_shot_name_takes_no_shot() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the empty-shot test did not run");
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let page = temp.path().join("index.html");
        fs::write(&page, "<h1>hi</h1>").expect("page");
        let out = temp.path().join("shots");
        fs::create_dir_all(&out).expect("out");
        let launch = LaunchOptions { sound: false };
        let mut browser = Browser::launch(&path, &launch).expect("launch");
        let options = Options {
            out_dir: out,
            target: file_url(&page),
            matrix_name: "custom".to_owned(),
            viewports: parse_viewports("390x844").expect("viewport"),
            steps: vec![json!({"shot": ""})],
            init_script: None,
            init_script_file: None,
            wait_for: None,
            resize_test: false,
            full_page: false,
            checks: true,
            sound: false,
            settle_ms: 600,
            timeout_ms: 20_000,
            viewport_timeout_ms: 240_000,
        };
        let mut texts = Vec::new();
        let viewports =
            run_viewports(&mut browser, &path, &launch, &options, &mut texts).expect("run");
        let states = viewports[0]["states"].as_array().expect("states");
        assert_eq!(states.len(), 1, "{states:?}");
    }

    #[test]
    fn a_null_step_reports_the_object_keys_error() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the null-step test did not run");
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let page = temp.path().join("index.html");
        fs::write(&page, "<h1>hi</h1>").expect("page");
        let out = temp.path().join("shots");
        fs::create_dir_all(&out).expect("out");
        let launch = LaunchOptions { sound: false };
        let mut browser = Browser::launch(&path, &launch).expect("launch");
        let options = Options {
            out_dir: out,
            target: file_url(&page),
            matrix_name: "custom".to_owned(),
            viewports: parse_viewports("390x844").expect("viewport"),
            steps: vec![Value::Null],
            init_script: None,
            init_script_file: None,
            wait_for: None,
            resize_test: false,
            full_page: false,
            checks: true,
            sound: false,
            settle_ms: 600,
            timeout_ms: 20_000,
            viewport_timeout_ms: 240_000,
        };
        let mut texts = Vec::new();
        let viewports =
            run_viewports(&mut browser, &path, &launch, &options, &mut texts).expect("run");
        let states = viewports[0]["states"].as_array().expect("states");
        assert_eq!(states.len(), 2, "{states:?}");
        assert_eq!(states[1]["name"], "step-1-failed");
        assert!(
            states[1]["findings"][0]["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("step {} failed. Cannot convert undefined or null to object"),
            "{}",
            states[1]
        );
    }

    #[test]
    fn a_browser_that_died_is_replaced_before_every_later_viewport() {
        let Some(path) = crate::shots::browser::find_browser() else {
            println!("no Chrome-family browser found; the relaunch test did not run");
            return;
        };
        let launch = LaunchOptions { sound: true };
        let mut browser = Browser::launch(&path, &launch).expect("launch");
        for _ in 0..2 {
            browser.stop_for_test();
            assert!(!browser.is_connected(), "a dead browser is not connected");
            ensure_browser(&mut browser, &path, &launch).expect("relaunch");
            assert!(browser.is_connected(), "the replacement is connected");
        }
    }

    #[test]
    fn an_interrupted_run_does_not_relaunch_the_browser() {
        assert!(relaunch_needed(false), "a dead browser is replaced");
        assert!(!relaunch_needed(true));
        crate::shots::cdp::mark_interrupted();
        assert!(!relaunch_needed(false), "no relaunch after an interrupt");
        crate::shots::cdp::clear_interrupted();
    }

    #[test]
    fn the_sizes_the_skills_quote_for_each_matrix_are_the_sizes_the_code_runs() {
        let sizes = |name: &str| -> Vec<String> {
            viewports_for(name)
                .expect("matrix")
                .into_iter()
                .map(|viewport| format!("{}x{}", viewport.w, viewport.h))
                .collect()
        };
        assert_eq!(
            sizes("phone"),
            [
                "320x568", "360x640", "390x844", "430x932", "844x390", "640x360"
            ]
        );
        let all = sizes("all");
        assert_eq!(all.len(), 15);
        assert!(all.iter().any(|size| size == "280x653"));
        assert!(all.iter().any(|size| size == "3440x1440"));
        assert_eq!(
            viewports_for("all")
                .expect("all")
                .iter()
                .filter(|viewport| viewport.name.starts_with("tablet"))
                .count(),
            2
        );
        assert_eq!(
            viewports_for("all")
                .expect("all")
                .iter()
                .filter(|viewport| viewport.w >= 1024 && viewport.dpr == 1.0)
                .count(),
            6
        );
        assert_eq!(sizes("all-rotate"), all);
    }

    #[test]
    fn laptops_and_desktops_are_not_touch_and_phones_and_tablets_are() {
        for viewport in viewports_for("desktop").expect("desktop") {
            assert!(!is_touch(&viewport), "{}", viewport.name);
        }
        for viewport in viewports_for("phone").expect("phone") {
            assert!(is_touch(&viewport), "{}", viewport.name);
        }
        assert!(is_touch(&parse_viewports("390x844@3").expect("custom")[0]));
        assert!(is_touch(&parse_viewports("844x390@2").expect("custom")[0]));
        assert!(is_touch(&parse_viewports("820x1180").expect("custom")[0]));
        assert!(!is_touch(&parse_viewports("900x1000").expect("custom")[0]));
    }

    #[test]
    fn a_duration_rounds_ties_up_like_to_fixed() {
        assert_eq!(seconds_text(1250), "1.3");
        assert_eq!(seconds_text(1150), "1.1");
        assert_eq!(seconds_text(1050), "1.1");
        assert_eq!(seconds_text(1005), "1.0");
    }

    #[test]
    fn a_custom_viewport_list_uses_width_height_and_an_optional_dpr() {
        let viewports = parse_viewports(" 390x844@3 , 844x390 ,320x568@2.5").expect("parse");
        assert_eq!(
            viewports,
            vec![
                Viewport {
                    name: "custom".to_owned(),
                    w: 390,
                    h: 844,
                    dpr: 3.0
                },
                Viewport {
                    name: "custom".to_owned(),
                    w: 844,
                    h: 390,
                    dpr: 1.0
                },
                Viewport {
                    name: "custom".to_owned(),
                    w: 320,
                    h: 568,
                    dpr: 2.5
                },
            ]
        );
        let error = parse_viewports("٣٩٠x٨٤٤").expect_err("non-ASCII digits");
        assert!(error.message.contains("Bad viewport"), "{error:?}");
        let error = parse_viewports("390").expect_err("bad viewport");
        assert_eq!(
            error.message,
            "Bad viewport \"390\". Use WIDTHxHEIGHT or WIDTHxHEIGHT@DPR, for example 390x844@3."
        );
        let error = viewports_for("huge").expect_err("bad matrix");
        assert_eq!(
            error.message,
            "Unknown matrix \"huge\". Choose standard, phone, tablet, desktop, all, all-rotate, or pass --viewports."
        );
    }

    #[test]
    fn steps_are_an_inline_json_array_or_a_file_that_holds_one() {
        let temp = tempfile::tempdir().expect("tempdir");
        let steps = parse_steps(
            Some(r#"[{"click":"text=Start"},{"wait":500}]"#),
            temp.path(),
        )
        .expect("inline");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["click"], json!("text=Start"));

        let file = temp.path().join("steps.json");
        fs::write(&file, r#"[{"shot":"playing"}]"#).expect("write");
        let steps = parse_steps(Some(file.to_str().expect("path")), temp.path()).expect("file");
        assert_eq!(steps[0]["shot"], json!("playing"));

        assert!(parse_steps(Some(r#"{"click":1}"#), temp.path()).is_err());
        assert!(parse_steps(Some(r#"not json"#), temp.path()).is_err());
        assert!(parse_steps(Some("missing.json"), temp.path()).is_err());
        assert!(
            parse_steps(Some(""), temp.path())
                .expect("empty")
                .is_empty()
        );
    }

    #[test]
    fn an_empty_viewports_or_init_script_option_is_absent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let parsed = args::parse(
            &[
                "https://example.test",
                "--viewports",
                "",
                "--init-script",
                "",
            ]
            .map(String::from),
            OPTIONS,
            true,
        )
        .expect("parse");
        let options = read_selection(&parsed, temp.path(), None).expect("options");
        assert_eq!(options.matrix_name, "standard");
        assert_eq!(
            options.viewports,
            viewports_for("standard").expect("standard")
        );
        assert_eq!(options.init_script, None);
        assert_eq!(options.init_script_file, None);

        let parsed = args::parse(
            &[
                "https://example.test",
                "--viewports",
                "",
                "--matrix",
                "phone",
            ]
            .map(String::from),
            OPTIONS,
            true,
        )
        .expect("parse");
        let options = read_selection(&parsed, temp.path(), None).expect("options");
        assert_eq!(options.matrix_name, "phone");
        assert_eq!(options.viewports, viewports_for("phone").expect("phone"));
    }

    #[test]
    fn an_init_script_and_a_steps_file_are_read_with_replacement_characters() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("steps.json"), b"[{\"shot\":\"\xff\"}]").expect("write");
        let steps = parse_steps(Some("steps.json"), temp.path()).expect("steps");
        assert_eq!(steps[0]["shot"], json!("\u{FFFD}"));

        fs::write(temp.path().join("init.js"), b"const s = '\xff';").expect("write");
        let parsed = args::parse(
            &["https://example.test", "--init-script", "init.js"].map(String::from),
            OPTIONS,
            true,
        )
        .expect("parse");
        let options = read_selection(&parsed, temp.path(), None).expect("options");
        assert_eq!(
            options.init_script.as_deref(),
            Some("const s = '\u{FFFD}';")
        );
    }

    #[test]
    fn a_relative_steps_file_is_read_from_the_command_cwd() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("steps.json"), r#"[{"shot":"playing"}]"#).expect("write");
        let steps =
            parse_steps(Some("steps.json"), temp.path()).expect("steps from the command cwd");
        assert_eq!(steps[0]["shot"], json!("playing"));
    }

    #[test]
    fn a_viewport_step_needs_a_width_and_a_height() {
        assert_eq!(resize_size("390x844").expect("size"), (390, 844));
        assert_eq!(resize_size("1280x720x2").expect("extra part"), (1280, 720));
        assert!(resize_size("390").is_err());
        assert!(resize_size("wide").is_err());
        assert!(resize_size("390xwide").is_err());
    }

    #[test]
    fn a_console_error_is_cut_to_240_utf16_units() {
        let text = format!("{}😀{}", "a".repeat(239), "b".repeat(10));
        let finding = problem_finding(super::super::PageProblem {
            kind: "console",
            text: text.clone(),
        });
        assert_eq!(
            finding.detail,
            format!("console.error. {}\u{FFFD}", "a".repeat(239))
        );
        let short = problem_finding(super::super::PageProblem {
            kind: "pageerror",
            text: "x".repeat(240),
        });
        assert_eq!(short.detail, format!("pageerror. {}", "x".repeat(240)));
    }

    #[test]
    fn a_target_becomes_a_file_url_or_keeps_its_own_address() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = temp.path().join("clean page.html");
        fs::write(&file, "<!doctype html>").expect("write");
        let url = resolve_target(file.to_str().expect("path"), temp.path()).expect("target");
        assert!(url.starts_with("file:///"), "{url}");
        assert!(url.ends_with("clean%20page.html"), "{url}");
        assert_eq!(
            resolve_target("https://example.test/a", temp.path()).expect("url"),
            "https://example.test/a"
        );
        assert_eq!(
            resolve_target("localhost:5173", temp.path()).expect("url"),
            "http://localhost:5173"
        );
        let folder = temp.path().join("site");
        fs::create_dir(&folder).expect("folder");
        fs::write(folder.join("index.html"), "<!doctype html>").expect("write");
        assert!(
            resolve_target(folder.to_str().expect("path"), temp.path())
                .expect("folder")
                .ends_with("site/index.html")
        );
        assert!(resolve_target("nope.html", temp.path()).is_err());
        let error = resolve_target("localhost:٣٠٠٠", temp.path()).expect_err("non-ASCII port");
        assert_eq!(
            error.message,
            "localhost:٣٠٠٠ is not a URL and no such file exists."
        );
    }

    #[test]
    fn a_target_and_an_out_path_lose_their_dots_like_path_resolve() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("index.html"), "<!doctype html>").expect("write");
        let dotted = format!("{}/./index.html", temp.path().display());
        let expected = file_url(&temp.path().join("index.html"));
        assert_eq!(
            resolve_target(&dotted, temp.path()).expect("dotted"),
            expected
        );
        assert_eq!(resolve_target(".", temp.path()).expect("dot"), expected);
        assert_eq!(
            resolve_path(temp.path(), Path::new("a/./b/../c")),
            temp.path().join("a/c")
        );
    }

    #[test]
    fn a_relative_goto_resolves_against_the_target() {
        assert_eq!(
            resolve_url("file:///tmp/site/index.html", "next.html"),
            "file:///tmp/site/next.html"
        );
        assert_eq!(
            resolve_url("file:///tmp/site/index.html", "/other/page.html"),
            "file:///other/page.html"
        );
        assert_eq!(
            resolve_url("http://localhost:5173/", "play"),
            "http://localhost:5173/play"
        );
        assert_eq!(
            resolve_url("http://localhost:5173/a/b", "../c"),
            "http://localhost:5173/c"
        );
        assert_eq!(resolve_url("http://h/a/b", "."), "http://h/a/");
        assert_eq!(resolve_url("http://h/a/b", ".."), "http://h/");
        assert_eq!(
            resolve_url("http://h/a/b", "//cdn.test/x"),
            "http://cdn.test/x"
        );
        assert_eq!(
            resolve_url("https://h/a", "//cdn.test/x"),
            "https://cdn.test/x"
        );
        assert_eq!(
            resolve_url("http://localhost:5173", "play"),
            "http://localhost:5173/play"
        );
        assert_eq!(
            resolve_url("file:///tmp/site/index.html", "?level=5"),
            "file:///tmp/site/index.html?level=5"
        );
        assert_eq!(
            resolve_url("http://localhost:5173/a/b?x=1#top", "next.html"),
            "http://localhost:5173/a/next.html"
        );
        assert_eq!(
            resolve_url("http://localhost:5173", "about:blank"),
            "about:blank"
        );
        assert_eq!(
            resolve_url("http://localhost:5173", "data:text/html,<h1>hi</h1>"),
            "data:text/html,<h1>hi</h1>"
        );
        assert_eq!(
            resolve_url("http://localhost:5173/a/b?x=1#top", ""),
            "http://localhost:5173/a/b?x=1"
        );
    }

    #[test]
    fn a_query_or_fragment_is_kept_as_written_and_empty_path_segments_survive() {
        assert_eq!(
            resolve_url("http://h/a/", "s?u=http://x"),
            "http://h/a/s?u=http://x"
        );
        assert_eq!(
            resolve_url("http://h/a/", "s?u=../x"),
            "http://h/a/s?u=../x"
        );
        assert_eq!(resolve_url("http://h/a/", "s#../x"), "http://h/a/s#../x");
        assert_eq!(resolve_url("http://h/a/", "b//c"), "http://h/a/b//c");
        assert_eq!(resolve_url("http://h/a/", ".//d"), "http://h/a//d");
        assert_eq!(resolve_url("http://h/a/", "a/../b?q"), "http://h/a/b?q");
    }

    #[test]
    fn run_through_the_cli_reports_a_missing_target_and_bad_input() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, _, err) = crate::cli::tests::run_in(temp.path(), temp.path(), &["shots"]);
        assert_eq!(code, 1);
        assert!(err.contains("Usage: 100x shots"));
        let (code, _, err) =
            crate::cli::tests::run_in(temp.path(), temp.path(), &["shots", "nope.html"]);
        assert_eq!(code, 1);
        assert!(err.contains("no such file"));
    }

    #[test]
    fn a_label_is_joined_under_the_shots_folder() {
        let base = Path::new("/work/.100x/shots");
        assert_eq!(label_dir(base, "run"), base.join("run"));
        assert_eq!(label_dir(base, "../x"), Path::new("/work/.100x/x"));
        assert_eq!(label_dir(base, "/abs"), base.join("abs"));
        assert_eq!(label_dir(base, "a/../../b"), Path::new("/work/.100x/b"));
    }

    #[test]
    fn a_bad_target_is_reported_before_a_bad_matrix() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (code, _, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["shots", "nope.html", "--matrix", "nope"],
        );
        assert_eq!(code, 1);
        assert!(err.contains("no such file"), "{err}");
    }

    #[test]
    fn an_empty_viewport_list_exits_one_with_a_clear_error() {
        let temp = tempfile::tempdir().expect("tempdir");
        let page = temp.path().join("index.html");
        fs::write(&page, "<!doctype html>").expect("write");
        let (code, _, err) = crate::cli::tests::run_in(
            temp.path(),
            temp.path(),
            &["shots", page.to_str().expect("path"), "--viewports", ","],
        );
        assert_eq!(code, 1);
        assert!(err.contains("No viewports"), "{err}");
    }

    /// A page with a button that reveals text and an overflow only at phone widths.
    fn write_page(folder: &Path) -> PathBuf {
        let file = folder.join("index.html");
        fs::write(
            &file,
            r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Shots fixture</title>
<style>
body { margin: 0; font: 16px/1.5 system-ui, sans-serif; }
#reveal { min-height: 48px; min-width: 48px; }
.wide { display: none; width: 600px; background: #eee; }
@media (max-width: 420px) { .wide { display: block; } }
</style>
</head>
<body>
<button id="reveal" type="button">Show the rest</button>
<p id="secret" hidden>Now revealed</p>
<div class="wide">This row is wider than a phone.</div>
<script>
document.getElementById('reveal').onclick = () => { document.getElementById('secret').hidden = false; };
</script>
</body>
</html>
"#,
        )
        .expect("write");
        file
    }

    #[test]
    fn shots_runs_the_phone_matrix_writes_its_files_seals_them_and_reports_overflow() {
        if find_browser().is_none() {
            println!("no browser found; skipping the shots integration test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = write_page(temp.path());
        let out = temp.path().join("shots");
        let steps = r##"[{"click":"#reveal"},{"shot":"revealed"}]"##;
        let (code, stdout, stderr) = crate::cli::tests::run_in(
            temp.path(),
            &global,
            &[
                "shots",
                page.to_str().expect("path"),
                "--matrix",
                "phone",
                "--steps",
                steps,
                "--out",
                out.to_str().expect("out"),
            ],
        );
        assert_eq!(code, 0, "{stdout}\n{stderr}");
        for name in [
            "matrix.json",
            "matrix.json.seal",
            "matrix.md",
            "contact-sheet.html",
            "contact-sheet.png",
        ] {
            assert!(out.join(name).exists(), "{name}");
        }
        assert_eq!(
            crate::seal::seal_state(&global, &out.join("matrix.json")),
            crate::seal::SealState::Ok
        );
        let matrix: Value =
            serde_json::from_str(&fs::read_to_string(out.join("matrix.json")).expect("read"))
                .expect("json");
        assert_eq!(matrix["viewports"].as_array().expect("viewports").len(), 6);
        let phone = matrix["viewports"]
            .as_array()
            .expect("viewports")
            .iter()
            .find(|viewport| viewport["id"] == "phone-390x844-3x")
            .expect("390 viewport");
        assert!(
            phone["states"][0]["findings"]
                .as_array()
                .expect("findings")
                .iter()
                .any(|finding| {
                    matches!(finding["check"].as_str(), Some("overflowX" | "zoomedOut"))
                        && finding["severity"] == "broken"
                }),
            "{}",
            phone["states"][0]["findings"]
        );
        let texts = fs::read_to_string(out.join("texts.txt")).expect("texts");
        assert!(texts.contains("Now revealed"), "{texts}");
        let png = fs::read(out.join("contact-sheet.png")).expect("sheet png");
        assert_eq!(&png[0..4], b"\x89PNG");
    }

    #[test]
    fn a_viewport_step_with_a_bad_size_reports_step_failed() {
        if find_browser().is_none() {
            println!("no browser found; skipping the viewport step test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = write_page(temp.path());
        let out = temp.path().join("out");
        let (json, _) = shots_json(
            temp.path(),
            &global,
            &out,
            &[
                page.to_string_lossy().into_owned(),
                "--viewports".to_owned(),
                "390x844@3".to_owned(),
                "--steps".to_owned(),
                r#"[{"viewport":"390"}]"#.to_owned(),
            ],
        );
        let states = json["viewports"][0]["states"].as_array().expect("states");
        let failed = states
            .iter()
            .find(|state| state["name"] == "step-1-failed")
            .expect("a failed step state");
        assert!(
            failed["findings"]
                .as_array()
                .expect("findings")
                .iter()
                .any(|finding| finding["check"] == "stepFailed"),
            "{failed}"
        );
    }

    fn fixture(folder: &Path, name: &str, html: &str) -> PathBuf {
        let file = folder.join(name);
        fs::write(&file, html).expect("write fixture");
        file
    }

    fn shots_json(cwd: &Path, global: &Path, out: &Path, args: &[String]) -> (Value, String) {
        let mut argv = vec!["shots".to_owned()];
        argv.extend(args.iter().cloned());
        argv.extend([
            "--out".to_owned(),
            out.to_str().expect("out").to_owned(),
            "--json".to_owned(),
        ]);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let (code, stdout, stderr) = crate::cli::tests::run_in(cwd, global, &argv);
        assert!([0, 1].contains(&code), "exit {code}: {stderr}");
        let json = serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("no JSON on stdout: {error}\n{stdout}\n{stderr}"));
        (json, stdout)
    }

    fn checks_of(viewport: &Value, state: usize) -> Vec<String> {
        viewport["states"][state]["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|finding| finding["check"].as_str().map(str::to_owned))
            .collect()
    }

    fn png_height(bytes: &[u8]) -> u32 {
        u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]])
    }

    #[test]
    fn a_clean_page_passes_the_standard_matrix_and_writes_every_artifact() {
        if find_browser().is_none() {
            println!("no browser found; skipping the clean matrix test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = fixture(
            temp.path(),
            "clean.html",
            include_str!("fixtures/clean.html"),
        );
        let out = temp.path().join("out");
        let (json, _) = shots_json(
            temp.path(),
            &global,
            &out,
            &[
                page.to_string_lossy().into_owned(),
                "--matrix".to_owned(),
                "standard".to_owned(),
            ],
        );
        let listed = json["viewports"].as_array().expect("viewports");
        assert_eq!(listed.len(), 6);
        for viewport in listed {
            assert_eq!(
                viewport["dpr"].to_string(),
                viewport["dpr"].as_i64().expect("whole dpr").to_string()
            );
            assert_eq!(
                viewport["states"][0]["size"]["dpr"].to_string(),
                viewport["dpr"].to_string()
            );
        }
        assert_eq!(
            json["summary"]["totals"],
            json!({"broken": 0, "weak": 0, "info": 0}),
            "{json}"
        );
        assert!(json["summary"]["examined"].as_u64().unwrap_or(0) > 30);
        for name in [
            "matrix.json",
            "matrix.json.seal",
            "matrix.md",
            "contact-sheet.html",
            "contact-sheet.png",
        ] {
            assert!(out.join(name).exists(), "{name}");
        }
        let sheet = fs::read(out.join("contact-sheet.png")).expect("contact sheet");
        assert_eq!(&sheet[1..4], b"PNG");
        assert!(
            png_height(&sheet) > 600,
            "sheet is {} px tall",
            png_height(&sheet)
        );
        let shots = fs::read_dir(&out)
            .expect("out")
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.ends_with(".png") && name != "contact-sheet.png"
            })
            .count();
        assert_eq!(shots, 6);
    }

    #[test]
    fn the_broken_fixture_reports_every_seeded_defect_on_a_phone() {
        if find_browser().is_none() {
            println!("no browser found; skipping the broken fixture test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = fixture(
            temp.path(),
            "broken.html",
            include_str!("fixtures/broken.html"),
        );
        let out = temp.path().join("out");
        let (json, _) = shots_json(
            temp.path(),
            &global,
            &out,
            &[
                page.to_string_lossy().into_owned(),
                "--viewports".to_owned(),
                "390x844@3".to_owned(),
            ],
        );
        let viewport = &json["viewports"][0];
        let checks = checks_of(viewport, 0);
        for expected in [
            "console",
            "zoomedOut",
            "truncated",
            "brokenImage",
            "canvas",
            "tinyTap",
            "tinyText",
            "viewportMeta",
        ] {
            assert!(
                checks.iter().any(|check| check == expected),
                "missing {expected}. Found {checks:?}"
            );
        }
        let canvas: Vec<&str> = viewport["states"][0]["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|finding| finding["check"] == "canvas")
            .filter_map(|finding| finding["detail"].as_str())
            .collect();
        let canvas = canvas.join(" | ");
        assert!(canvas.contains("blurry"), "{canvas}");
        assert!(canvas.contains("stretched"), "{canvas}");
        assert!(
            viewport["states"][0]["findings"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|finding| finding["check"] == "console"
                    && finding["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("boom"))),
            "console.error text is reported"
        );
    }

    #[test]
    fn text_that_runs_out_of_its_chip_or_button_is_reported() {
        if find_browser().is_none() {
            println!("no browser found; skipping the spill fixture test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = fixture(
            temp.path(),
            "spill.html",
            include_str!("fixtures/spill.html"),
        );
        let out = temp.path().join("out");
        let (json, _) = shots_json(
            temp.path(),
            &global,
            &out,
            &[
                page.to_string_lossy().into_owned(),
                "--viewports".to_owned(),
                "390x844@3".to_owned(),
            ],
        );
        let findings = json["viewports"][0]["states"][0]["findings"]
            .as_array()
            .expect("findings");
        let spill: Vec<&Value> = findings
            .iter()
            .filter(|finding| finding["check"] == "spill")
            .collect();
        let sels: Vec<&str> = spill
            .iter()
            .filter_map(|finding| finding["sel"].as_str())
            .collect();
        assert!(sels.contains(&"#narrow > b"), "{sels:?}");
        assert!(sels.contains(&"#narrow > small"), "{sels:?}");
        assert!(sels.contains(&"#dear"), "{sels:?}");
        assert!(
            !sels
                .iter()
                .any(|sel| sel.contains("#roomy") || sel.contains("#wrap")),
            "{sels:?}"
        );
        assert!(
            spill.iter().all(|finding| finding["severity"] == "broken"),
            "{sels:?}"
        );
        let dear = spill
            .iter()
            .find(|finding| finding["sel"] == "#dear")
            .expect("#dear");
        let detail = dear["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("sticks out of its own box by"), "{detail}");
        assert!(detail.contains("on the right"), "{detail}");
        assert!(
            !findings
                .iter()
                .any(|finding| finding["check"] == "truncated"),
            "the visually hidden screen reader label is not a clipped text"
        );
    }

    #[test]
    fn a_modal_limits_the_overlap_check_and_a_fading_modal_still_counts() {
        if find_browser().is_none() {
            println!("no browser found; skipping the modal fixture test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let run = |name: &str, html: &str| {
            let page = fixture(temp.path(), name, html);
            let out = temp.path().join(format!("out-{}", name.replace('.', "-")));
            shots_json(
                temp.path(),
                &global,
                &out,
                &[
                    page.to_string_lossy().into_owned(),
                    "--viewports".to_owned(),
                    "390x844@3".to_owned(),
                ],
            )
        };
        let (modal, _) = run("modal-open.html", include_str!("fixtures/modal-open.html"));
        assert!(
            !checks_of(&modal["viewports"][0], 0)
                .iter()
                .any(|check| check == "overlap"),
            "{}",
            modal["viewports"][0]["states"][0]["findings"]
        );
        let (plain, _) = run(
            "overlay-open.html",
            include_str!("fixtures/overlay-open.html"),
        );
        assert!(
            checks_of(&plain["viewports"][0], 0)
                .iter()
                .any(|check| check == "overlap"),
            "{}",
            plain["viewports"][0]["states"][0]["findings"]
        );
        let (entrance, _) = run(
            "modal-entrance.html",
            include_str!("fixtures/modal-entrance.html"),
        );
        let state = &entrance["viewports"][0]["states"][0];
        assert!(
            !checks_of(&entrance["viewports"][0], 0)
                .iter()
                .any(|check| check == "overlap"),
            "{}",
            state["findings"]
        );
        assert!(
            temp.path()
                .join("out-modal-entrance-html")
                .join(state["shot"].as_str().unwrap_or_default())
                .exists()
        );
    }

    #[test]
    fn texts_hold_the_strings_a_person_reads_once_each() {
        if find_browser().is_none() {
            println!("no browser found; skipping the strings fixture test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = fixture(
            temp.path(),
            "strings.html",
            include_str!("fixtures/strings.html"),
        );
        let out = temp.path().join("out");
        let page_path = page.to_string_lossy().into_owned();
        let (code, stdout, stderr) = crate::cli::tests::run_in(
            temp.path(),
            &global,
            &[
                "shots",
                &page_path,
                "--viewports",
                "390x844@2,1440x900@1",
                "--out",
                out.to_str().expect("out"),
            ],
        );
        assert!([0, 1].contains(&code), "exit {code}: {stderr}");
        let json: Value =
            serde_json::from_str(&fs::read_to_string(out.join("matrix.json")).expect("matrix"))
                .expect("json");
        let text = fs::read_to_string(out.join("texts.txt")).expect("texts");
        let lines: Vec<&str> = text.trim_end().split('\n').collect();
        assert_eq!(json["strings"].as_u64().unwrap_or(0), lines.len() as u64);
        assert!(stdout.contains("strings the page showed, one per line"));
        assert_eq!(
            lines.len(),
            lines.iter().collect::<std::collections::HashSet<_>>().len()
        );
        for shown in [
            "Welcome back, friend",
            "Press Start to begin, or read the rules first.",
            "First line",
            "Second line after a break",
            "One item",
            "Another item",
            "Open the settings menu",
            "A friendly fox",
            "Type your name here",
            "Your name",
            "Send it now",
            "Screen reader only words",
            "Closed details summary",
            "Open details summary",
            "Text inside an open details",
            "Chart title for readers",
            "Chart label",
            "Words a script wrote after load",
        ] {
            assert!(lines.contains(&shown), "missing {shown:?}. Got {lines:?}");
        }
        for hidden in [
            "Display none text",
            "Hidden visibility text",
            "Text inside a closed details",
            "A string inside the script source",
            "Please turn on scripts",
            "Meta text nobody sees on the page",
            "Strings page title",
            "WELCOME BACK, FRIEND",
        ] {
            assert!(
                !lines.iter().any(|line| line.contains(hidden)),
                "{hidden:?} should not be there"
            );
        }
        assert!(!lines.contains(&"⚙"), "a lone symbol is not copy");
    }

    #[test]
    fn a_full_page_shot_of_a_tall_page_is_a_picture() {
        if find_browser().is_none() {
            println!("no browser found; skipping the tall page test");
            return;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let page = fixture(temp.path(), "tall.html", include_str!("fixtures/tall.html"));
        let out = temp.path().join("out");
        let (json, _) = shots_json(
            temp.path(),
            &global,
            &out,
            &[
                page.to_string_lossy().into_owned(),
                "--viewports".to_owned(),
                "390x844@2".to_owned(),
                "--full-page".to_owned(),
            ],
        );
        let state = &json["viewports"][0]["states"][0];
        assert_eq!(
            json["summary"]["totals"]["broken"], 0,
            "{}",
            state["findings"]
        );
        let png = fs::read(out.join(state["shot"].as_str().expect("shot"))).expect("shot");
        assert!(
            png_height(&png) >= 16000,
            "the picture is {} px tall",
            png_height(&png)
        );
    }
}
