// Modified for Distill by Samuel Fajreldines, 2026.
//! The prompt in `.100x/project.md` and its check (upstream `lib/prompt.mjs`, `100x prompt`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::project::triggers::trigger_hits;
use crate::{CmdResult, Ctx, Fail, args, config, git, project};

pub const USAGE: &str = "
100x prompt [show] [--with-brief] [--where <dir>] [--out <file>]
100x prompt check [--json]

The prompt is the plan an agent writes for itself in .100x/project.md before it builds: what to read first, the rules, the riskiest
unknown, the asks, the scope, the test material, what not to do, and what the judge presses on. The guide to writing it is
references/prompt.md in the skill.
check lists what is wrong: a section that is missing, there twice or still the template's hint. A \"none:\" with no reason, or in a
section that cannot be none. Fewer than three rules, two judge questions, or three asks that count (a dropped ask does not). A riskiest
unknown with no question mark. A code fence or comment that never closes. Exit code 1 when anything is. It counts what is there, and
does not judge how good it is. A run that began before this step has no .100x/prompt-step file, and passes. So does a mockup.
show prints the prompt as one text to paste after the skill name in another chat: the goal first, then a WHERE line, then each section
that holds something. A section that says \"none:\" is left out, and so are dropped asks. It refuses while check has anything to say.
--with-brief adds the owner's words at the end. --where names the folder the other chat works in (a relative path starts at the project
folder), and the WHERE line then says nothing about this one. --out writes the text to a file.
Words in the text that would turn on a mode in the other chat are listed on stderr, with their line.
";

const ASKS_HINT: &str = r#"<!-- One line per distinct ask in the brief, constraints and moment requests included. Write each as "- [ ] 1. the ask, and the evidence that will close it".
     Then add one proof ask for each claim the stages cannot see for themselves, then packaging, then stretch asks marked "(stretch)".
     Close each before finishing as "- [x] 1. the ask (evidence: where it lives)" or "- [~] 1. the ask (dropped: the reason)". -->"#;

/// One section of the prompt, in the order the template writes them.
#[derive(Debug, Clone, Copy)]
pub struct Spec {
    pub name: &'static str,
    pub says: &'static str,
    pub none: bool,
    pub min_lines: Option<usize>,
    pub min_question: bool,
    pub hint: Option<&'static str>,
    pub extra: bool,
}

pub const SECTIONS: &[Spec] = &[
    Spec {
        name: "Brief",
        says: "The owner's brief, word for word. Put it in a fenced block when it has lines that start with \"## \".",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Goal",
        says: "Start with a verb. One sentence, then what it is and is not, with the examples that make each word mean one thing.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Read first",
        says: "One line per source: a path or an address, then what to take from it. Read what the brief names, what is already here, what the owner built that is alike, and the primary sources.",
        none: true,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Rules",
        says: "Three to six rules that settle trade-offs, as \"X, not Y\", each with where it stops.",
        none: false,
        min_lines: Some(3),
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Riskiest unknown",
        says: "One sentence. Then the two or three questions the first try answers, and what changes when an answer is no.",
        none: false,
        min_lines: None,
        min_question: true,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Asks",
        says: "",
        none: false,
        min_lines: Some(3),
        min_question: false,
        hint: Some(ASKS_HINT),
        extra: false,
    },
    Spec {
        name: "Scope",
        says: "What is in, what is out, the platforms and sizes, where each part lives, and what it says plainly it cannot do.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Test material",
        says: "The exact inputs to try it on: paths and sizes, what is read only, what is copied before it changes, and what never leaves this folder.",
        none: true,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Do not",
        says: "The hazards of this problem, and what it may not run, install or write. The standing rules are in the skill, so leave them out.",
        none: true,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Assumptions",
        says: "One line per thing you decided instead of asking.",
        none: true,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Must not break",
        says: "The one thing that must not be wrong, and its kind from references/must-not-break.md.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Properties",
        says: "The verifiable properties of the part that has logic, one line each for state, transitions, preconditions, postconditions, invariants and liveness with its assumption, in the repo's names (references/properties.md). Write \"none: <reason>\" when nothing can be stated, such as a page of copy.",
        none: true,
        min_lines: Some(3),
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Moment",
        says: "The moment that makes someone say they want this. One sentence.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Judge focus",
        says: "Two to six questions the judge must press, each one answerable by running the thing, such as the math, the first minute or the error messages.",
        none: false,
        min_lines: Some(2),
        min_question: false,
        hint: None,
        extra: false,
    },
    Spec {
        name: "Stack and run",
        says: "Stack, run command, URL.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: true,
    },
    Spec {
        name: "Modifiers",
        says: "The number phrases in effect and what each one set. Write \"none\" if there are none.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: true,
    },
    Spec {
        name: "Pre-flight",
        says: "The lines sent to the owner at the start, as sent.",
        none: false,
        min_lines: None,
        min_question: false,
        hint: None,
        extra: true,
    },
];

/// `100x init` writes this file next to the project.md of a run it starts.
pub const PROMPT_MARKER: &str = "prompt-step";
pub const PROMPT_MARKER_TEXT: &str = "This run starts with the prompt step, so `100x prompt check` and `100x finish` hold .100x/project.md to it. Delete this file to turn that off. `100x init` writes it again until the run has begun.\n";

fn hint_of(spec: &Spec) -> String {
    if let Some(hint) = spec.hint {
        return hint.to_owned();
    }
    let none = if spec.none {
        " Write \"none: <reason>\" when there is nothing to put here."
    } else {
        ""
    };
    format!("<!-- {}{none} -->", spec.says)
}

/// The project.md `100x init` writes.
pub fn project_template(name: &str) -> String {
    let sections: Vec<String> = SECTIONS
        .iter()
        .map(|spec| format!("## {}\n{}\n", spec.name, hint_of(spec)))
        .collect();
    format!("# {name}\n\n{}", sections.join("\n"))
}

fn none_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)^none\b[.!]?[ \t]*(?::[ \t]*([\s\S]*))?$").expect("none"))
}

fn weak_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:n/?a|not applicable|nothing|none|no|-+)\.?$").expect("weak")
    })
}

fn subheading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[ \t]*#{3,}\s").expect("subheading"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Missing,
    Twice,
    Hint,
    BareNone,
    NoNone,
    LongNone,
    WeakNone { reason: String },
    None { reason: String },
    Thin { got: String, skipped: bool },
    NoQuestion,
    Text,
}

fn count(noun_count: usize, noun: &str) -> String {
    format!(
        "{noun_count} {noun}{}",
        if noun_count == 1 { "" } else { "s" }
    )
}

/// What one section of project.md holds.
fn read_spec(text: &str, spec: &Spec) -> Shape {
    let headings = project::heading_count(text, spec.name);
    if headings == 0 {
        return Shape::Missing;
    }
    if headings > 1 {
        return Shape::Twice;
    }
    let lines = project::section_lines(text, spec.name);
    let body = lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    if body.is_empty() {
        return Shape::Hint;
    }
    if let Some(hit) = none_re().captures(&body) {
        let reason = hit
            .get(1)
            .map(|hit| hit.as_str().trim().to_owned())
            .unwrap_or_default();
        if reason.is_empty() {
            return Shape::BareNone;
        }
        if !spec.none {
            return Shape::NoNone;
        }
        if reason.contains('\n') {
            return Shape::LongNone;
        }
        if weak_re().is_match(&reason) || reason.split_whitespace().count() < 3 {
            return Shape::WeakNone { reason };
        }
        return Shape::None { reason };
    }
    let filled: Vec<&project::SectionLine> = lines
        .iter()
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    let own: Vec<&project::SectionLine> = filled
        .iter()
        .copied()
        .filter(|line| line.own && !subheading_re().is_match(&line.text))
        .collect();
    if let Some(minimum) = spec.min_lines
        && own.len() < minimum
    {
        return Shape::Thin {
            got: count(own.len(), "line"),
            skipped: filled.len() > own.len(),
        };
    }
    if spec.min_question && !own.iter().any(|line| line.text.contains('?')) {
        return Shape::NoQuestion;
    }
    Shape::Text
}

fn or_none(spec: &Spec) -> &'static str {
    if spec.none {
        ", or put \"none: <reason>\" under it"
    } else {
        ""
    }
}

fn min_tip(spec: &Spec) -> &'static str {
    match spec.name {
        "Rules" => "Write three to six rules, one per line.",
        "Riskiest unknown" => {
            "Write the questions the first try answers, and what changes when an answer is no."
        }
        "Properties" => {
            "Write one line each for state, transitions, preconditions, postconditions, invariants and liveness, or none with the reason."
        }
        "Judge focus" => "Write two to six questions, one per line.",
        _ => spec.says,
    }
}

fn message(shape: &Shape, spec: &Spec) -> String {
    let name = spec.name;
    match shape {
        Shape::Missing => format!(
            "## {name} is missing in project.md. Write it{}.",
            or_none(spec)
        ),
        Shape::Twice => format!("## {name} is in project.md twice. Keep one."),
        Shape::Hint => format!(
            "## {name} in project.md is still the template's hint. Write it{}.",
            or_none(spec)
        ),
        Shape::BareNone => format!(
            "## {name} in project.md says \"none\" and no reason. Write \"none: <the reason, in a few words>\"."
        ),
        Shape::NoNone => format!("## {name} in project.md cannot be none. Write it."),
        Shape::LongNone => format!(
            "## {name} in project.md starts with \"none:\" and goes on for more lines. Keep the none to one line, or write the section."
        ),
        Shape::WeakNone { reason } => format!(
            "## {name} in project.md says none for a reason that says nothing (\"{reason}\"). Say why in a few words, such as \"none: nothing like this in the folder\"."
        ),
        Shape::Thin { got, skipped } => format!(
            "## {name} in project.md has {got} and needs at least {}{}. {}",
            spec.min_lines.unwrap_or(0),
            if *skipped {
                " (lines in a code fence are a quotation and subheadings are titles, so they do not count)"
            } else {
                ""
            },
            min_tip(spec)
        ),
        Shape::NoQuestion => format!(
            "## {name} in project.md has no question mark. {}",
            min_tip(spec)
        ),
        Shape::None { .. } | Shape::Text => String::new(),
    }
}

fn asks_message(counted: usize, listed: usize) -> String {
    let has = if counted > 0 {
        format!(
            "has {} that count and needs at least 3",
            count(counted, "ask")
        )
    } else if listed > 0 {
        "has no ask that counts".to_owned()
    } else {
        "has no ask".to_owned()
    };
    format!(
        "## Asks in project.md {has}{}. List each as \"- [ ] 1. the ask, and the evidence that will close it\".",
        if listed > counted {
            ", and dropped asks do not count"
        } else {
            ""
        }
    )
}

fn unclosed_message(unclosed: &project::Unclosed) -> String {
    let kind = if unclosed.kind == "fence" {
        "A code fence"
    } else {
        "A comment"
    };
    format!(
        "{kind} that opens on line {} of project.md never closes, so every section after it is hidden. Close it{}.",
        unclosed.line,
        if unclosed.kind == "fence" {
            " with a line that holds only the fence marker"
        } else {
            " with -->"
        }
    )
}

/// Which way a run is held to the prompt.
pub fn prompt_style(root: &Path) -> Result<&'static str, Fail> {
    let run = project::read_run(root)?;
    if run.get("mode").and_then(Value::as_str) == Some("mockup") {
        return Ok("mockup");
    }
    Ok(if project::state_file(root, &[PROMPT_MARKER]).exists() {
        "prompt"
    } else {
        "older"
    })
}

/// Property checks are on unless the owner turned them off with verify.enabled false.
pub fn verify_on(cwd: &Path, global: &Path) -> bool {
    config::load(cwd, global)
        .map(|loaded| {
            config::get_path(&loaded.effective, "verify.enabled") != Some(&Value::Bool(false))
        })
        .unwrap_or(true)
}

pub fn check_prompt(root: &Path, global: &Path) -> Result<Value, Fail> {
    let text = fs::read_to_string(project::state_file(root, &["project.md"])).unwrap_or_default();
    let style = prompt_style(root)?;
    let mut problems: Vec<Value> = Vec::new();
    let mut written: Vec<Value> = Vec::new();
    let mut none: Vec<Value> = Vec::new();
    let mut asks_count = 0;
    if style == "prompt" {
        let mut problem = |section: &str, message: String| {
            problems.push(json!({ "section": section, "message": message }));
        };
        let scanned = project::scan(&text);
        if let Some(unclosed) = &scanned.unclosed {
            problem("file", unclosed_message(unclosed));
        }
        for spec in SECTIONS.iter().filter(|spec| spec.extra) {
            if project::heading_count(&text, spec.name) > 1 {
                problem(spec.name, message(&Shape::Twice, spec));
            }
        }
        let verifying = verify_on(root, global);
        for spec in SECTIONS.iter().filter(|spec| !spec.extra) {
            if spec.name == "Properties" && !verifying {
                continue;
            }
            if spec.name == "Asks" {
                let headings = project::heading_count(&text, spec.name);
                let found = project::read_asks(root);
                let asks = found
                    .get("asks")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                asks_count = asks
                    .iter()
                    .filter(|ask| ask.get("status").and_then(Value::as_str) != Some("dropped"))
                    .count();
                if headings == 0 {
                    problem(spec.name, message(&Shape::Missing, spec));
                } else if headings > 1 {
                    problem(spec.name, message(&Shape::Twice, spec));
                } else if asks_count < 3 {
                    problem(spec.name, asks_message(asks_count, asks.len()));
                } else {
                    written.push(Value::String(spec.name.to_owned()));
                }
                continue;
            }
            match read_spec(&text, spec) {
                Shape::Text => written.push(Value::String(spec.name.to_owned())),
                Shape::None { reason } => none.push(json!({ "name": spec.name, "reason": reason })),
                shape => problem(spec.name, message(&shape, spec)),
            }
        }
    }
    let errors: Vec<Value> = problems
        .iter()
        .filter_map(|problem| problem.get("message").cloned())
        .collect();
    let mut out = Map::new();
    out.insert("style".to_owned(), Value::String(style.to_owned()));
    out.insert("problems".to_owned(), Value::Array(problems));
    out.insert("written".to_owned(), Value::Array(written));
    out.insert("none".to_owned(), Value::Array(none));
    out.insert("asks".to_owned(), json!(asks_count));
    out.insert("ok".to_owned(), Value::Bool(errors.is_empty()));
    out.insert("errors".to_owned(), Value::Array(errors));
    Ok(Value::Object(out))
}

/// The text of a section, or nothing when it is empty or says none on one line.
pub fn written_section(text: &str, name: &str) -> String {
    let body = project::section(text, name);
    match none_re().captures(&body) {
        Some(hit)
            if !hit
                .get(1)
                .is_some_and(|reason| reason.as_str().contains('\n')) =>
        {
            String::new()
        }
        _ => body,
    }
}

const EXPORT_ORDER: &[&str] = &[
    "Read first",
    "Rules",
    "Riskiest unknown",
    "Asks",
    "Scope",
    "Test material",
    "Do not",
    "Assumptions",
    "Must not break",
    "Properties",
    "Moment",
    "Judge focus",
];

fn export_title(name: &str) -> &str {
    if name == "Assumptions" {
        "Choices already made"
    } else {
        name
    }
}

/// The notes at the end of an ask, "(evidence: x)" or "(dropped: x)", when they are the last things on the line.
fn without_note(ask: &str) -> String {
    static NOTE: OnceLock<Regex> = OnceLock::new();
    let note = NOTE.get_or_init(|| Regex::new(r"(?i)\s*\((?:evidence|dropped)\s*:").expect("note"));
    for hit in note.find_iter(ask) {
        let open = ask[hit.start()..hit.end()]
            .find('(')
            .map_or(hit.start(), |at| hit.start() + at);
        let mut depth = 0_i32;
        let mut close = None;
        for (offset, character) in ask[open..].char_indices() {
            match character {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(close) = close
            && ask[close + 1..].trim().is_empty()
        {
            return without_note(&ask[..hit.start()]);
        }
    }
    ask.to_owned()
}

/// "- [ ] 1. the ask (evidence: x)" reads in a chat as "1. the ask".
fn asks_as_text(lines: &[project::SectionLine]) -> String {
    static BOX: OnceLock<Regex> = OnceLock::new();
    let boxed = BOX.get_or_init(|| Regex::new(r"^(\s*)[-*]\s+\[[ xX]\]\s+(.*)$").expect("ask box"));
    let dropped = Regex::new(r"^\s*[-*]\s+\[~\]").expect("dropped ask");
    lines
        .iter()
        .filter(|line| !(line.own && dropped.is_match(&line.text)))
        .map(|line| {
            if line.own
                && let Some(hit) = boxed.captures(&line.text)
            {
                return format!(
                    "{}{}",
                    hit.get(1).map_or("", |indent| indent.as_str()),
                    without_note(hit.get(2).map_or("", |ask| ask.as_str()))
                );
            }
            line.text.clone()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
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

fn where_block(root: &Path, where_: Option<&Path>) -> String {
    let dir = resolved(root, where_.unwrap_or(Path::new(".")));
    let mut state = String::new();
    if where_.is_none() {
        let inside =
            git::git(root, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
        let branch = git::git(root, &["symbolic-ref", "--short", "-q", "HEAD"]);
        let head = git::git(root, &["rev-parse", "--short", "HEAD"]);
        state = if !inside {
            " It is not a git repository yet.".to_owned()
        } else {
            format!(
                " It is a git repository{}{}.",
                branch.map_or(String::new(), |branch| format!(" on branch {branch}")),
                head.map_or(", with no commits yet".to_owned(), |head| format!(
                    ", at {head}"
                ))
            )
        };
    }
    format!(
        "WHERE\nWork in {}.{state} Commit locally and often. Never push, force or rewrite published history. Read what this prompt names, and change nothing outside this folder.",
        dir.display()
    )
}

/// One text to paste after the skill name, and the phrases in it that would turn on a mode there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub text: String,
    pub notes: Vec<String>,
}

pub fn render_prompt(root: &Path, with_brief: bool, where_: Option<&Path>) -> Rendered {
    let text = fs::read_to_string(project::state_file(root, &["project.md"])).unwrap_or_default();
    let mut parts = vec![project::section(&text, "Goal"), where_block(root, where_)];
    for name in EXPORT_ORDER {
        let body = if *name == "Asks" {
            asks_as_text(&project::section_lines(&text, name))
        } else {
            written_section(&text, name)
        };
        if !body.is_empty() {
            parts.push(format!("{}\n{body}", export_title(name).to_uppercase()));
        }
    }
    if with_brief {
        let brief = project::section(&text, "Brief");
        if !brief.is_empty() {
            parts.push(format!("THE OWNER'S WORDS\n{brief}"));
        }
    }
    let out = format!(
        "{}\n",
        parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    );
    let notes = trigger_hits(&out)
        .into_iter()
        .map(|hit| {
            format!(
                "Line {} has \"{}\". After the skill name, that turns on {}.",
                hit.line, hit.found, hit.turns
            )
        })
        .collect();
    Rendered { text: out, notes }
}

fn flag_order(argv: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for arg in argv {
        let Some(body) = arg.strip_prefix("--") else {
            continue;
        };
        let name = body.split('=').next().unwrap_or(body);
        if ["json", "with-brief", "where", "out"].contains(&name)
            && !seen.iter().any(|known| known == name)
        {
            seen.push(name.to_owned());
        }
    }
    seen
}

pub fn run(ctx: &mut Ctx<'_>, argv: &[String]) -> CmdResult {
    let parsed = args::parse(
        argv,
        &[
            ("json", false),
            ("with-brief", false),
            ("where", true),
            ("out", true),
        ],
        true,
    )?;
    let (sub, extra) = match parsed.positionals.split_first() {
        Some((sub, extra)) => (sub.as_str(), extra),
        None => ("show", &[][..]),
    };
    if !extra.is_empty() || !["show", "check"].contains(&sub) {
        return Err(Fail::new(format!(
            "unknown prompt command \"{}\". Use show or check.",
            parsed.positionals.join(" ")
        )));
    }
    for flag in flag_order(argv) {
        let for_sub = if flag == "json" { "check" } else { "show" };
        if for_sub != sub {
            return Err(Fail::new(format!(
                "--{flag} is for `100x prompt {for_sub}`, not {sub}."
            )));
        }
    }
    let root = project::require_root(&ctx.cwd, &ctx.global)?;
    if !project::state_file(&root, &["project.md"]).exists() {
        return Err(Fail::new(
            "There is no .100x/project.md here. Write it first, from `100x init`.",
        ));
    }
    let check = check_prompt(&root, &ctx.global)?;
    let style = check.get("style").and_then(Value::as_str).unwrap_or("");
    let ok = check.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if sub == "check" {
        if parsed.flag("json") {
            ctx.say(
                serde_json::to_string_pretty(&check)
                    .map_err(|error| Fail::new(error.to_string()))?,
            );
        } else if style == "older" {
            ctx.say("project.md is from before the prompt step. Nothing to check.");
        } else if style == "mockup" {
            ctx.say("A mockup does not need the prompt. Nothing to check.");
        } else if ok {
            let written = check
                .get("written")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let none = check
                .get("none")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let asks = check.get("asks").and_then(Value::as_i64).unwrap_or(0);
            ctx.say(format!(
                "prompt ok. {written} written, {none} marked none, {asks} asks"
            ));
        } else {
            for error in check
                .get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(error) = error.as_str() {
                    ctx.say(error);
                }
            }
            ctx.say("references/prompt.md in the skill says how to write each one.");
        }
        return Ok(i32::from(!ok));
    }
    if style == "prompt" && !ok {
        let errors: Vec<String> = check
            .get("errors")
            .and_then(Value::as_array)
            .map(|errors| {
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|error| format!("- {error}"))
                    .collect()
            })
            .unwrap_or_default();
        return Err(Fail::new(format!(
            "The prompt is not finished, so there is nothing to export yet.\n{}\nFix these, then run this again.",
            errors.join("\n")
        )));
    }
    if style == "older" {
        ctx.warn("note. This project.md is from before the prompt step, so the text holds only what it has.");
    }
    if style == "mockup" {
        ctx.warn("note. A mockup has no prompt, so the text holds only what its project.md has.");
    }
    let rendered = render_prompt(
        &root,
        parsed.flag("with-brief"),
        parsed
            .value("where")
            .filter(|where_| !where_.is_empty())
            .map(Path::new),
    );
    for note in &rendered.notes {
        ctx.warn(format!("note. {note}"));
    }
    let Some(out) = parsed.value("out").filter(|out| !out.is_empty()) else {
        ctx.print(&rendered.text);
        return Ok(0);
    };
    let file = resolved(&ctx.cwd, Path::new(out));
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&file, &rendered.text)?;
    ctx.say(format!(
        "prompt {} ({} lines)",
        file.display(),
        rendered.text.split('\n').count()
    ));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tests::run_in;

    const PROJECT_MD: &str = r#"# Demo

## Brief
Make a thing that glows.

## Asks
- [x] a thing that glows (evidence: shots/final)
- [~] print view (dropped: out of scope)

## Moment
It glows.
"#;

    const PROMPT_MD: &str = r#"# Demo

## Brief
Make a thing that glows.

## Goal
Make a thing that glows and shows its total, on one screen, with no accounts and no sound.

## Read first
- README.md, how the glow is named.

## Rules
- Glow, not flicker. Stop at 60 frames.
- Honest total, not a flattering one. Stop at a reload.
- One screen, not three. Stop at 390 wide.

## Riskiest unknown
The glow does not hold attention. Does it hold for 60 seconds? If it does not, the idea is cut.

## Asks
- [x] 1. a thing that glows (evidence: shots/final)
- [x] 2. its total shows (evidence: `npm test`, 3 passing)
- [x] 3. one command runs it (evidence: `npm start`, README line 3)
- [~] 4. print view (dropped: out of scope)

## Scope
In: one screen at 390 wide. Out: accounts and sound.

## Test material
none: no outside files are needed

## Do not
- Do not play sound.

## Assumptions
- Phone first means a web page, because the brief names no store.

## Must not break
The glow stays on after a reload, and the total never goes down.

## Properties
- State: the glow is on or off, and the total is a whole number of cents.
- Transitions: tap turns the glow on, reload keeps it, reset turns it off.
- Invariants: the total never goes down.

## Moment
The first tap lights the whole screen.

## Judge focus
- Does it glow in the first second?
- Is the total right after a reload?
"#;

    struct Box {
        temp: tempfile::TempDir,
        root: PathBuf,
        global: PathBuf,
    }

    impl Box {
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("tempdir");
            let root = temp.path().join("project");
            std::fs::create_dir_all(&root).expect("project");
            let global = temp.path().join("global");
            Self { temp, root, global }
        }

        fn init(&self) {
            let result = run_in(&self.root, &self.global, &["init", "--no-git"]);
            assert_eq!(result.0, 0, "{}", result.2);
        }

        fn set_project(&self, text: &str) {
            self.init();
            std::fs::write(self.root.join(".100x/project.md"), text).expect("project.md");
        }

        fn run(&self, argv: &[&str]) -> (i32, String, String) {
            run_in(&self.root, &self.global, argv)
        }

        fn check(&self, text: &str) -> Value {
            self.set_project(text);
            check_prompt(&self.root, &self.global).expect("prompt check")
        }

        fn marker(&self) -> PathBuf {
            self.root.join(".100x").join(PROMPT_MARKER)
        }
    }

    fn with_section_of(text: &str, name: &str, body: &str) -> String {
        let heading = format!("## {name}\n");
        let Some(start) = text.find(&heading) else {
            return text.to_owned();
        };
        let body_start = start + heading.len();
        let end = text[body_start..]
            .find("\n## ")
            .map_or(text.len(), |at| body_start + at);
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..body_start]);
        out.push_str(body);
        out.push('\n');
        out.push_str(&text[end..]);
        out
    }

    fn with_section(name: &str, body: &str) -> String {
        with_section_of(PROMPT_MD, name, body)
    }

    fn problems(result: &Value) -> Vec<String> {
        result
            .get("problems")
            .and_then(Value::as_array)
            .map(|problems| {
                problems
                    .iter()
                    .filter_map(|problem| problem.get("message"))
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_broken_run_json_is_not_swallowed_by_prompt_check() {
        let boxed = Box::new();
        boxed.init();
        std::fs::remove_file(boxed.marker()).expect("marker");
        std::fs::write(boxed.root.join(".100x/project.md"), "# x\n").expect("project.md");
        std::fs::write(boxed.root.join(".100x/run.json"), "{ not json").expect("run.json");
        let (code, _out, err) = boxed.run(&["prompt", "check"]);
        assert_eq!(code, 1);
        assert!(err.contains("Invalid JSON"), "{err}");
    }

    #[test]
    fn init_writes_every_section_in_order_with_a_hint_and_the_marker() {
        let boxed = Box::new();
        boxed.init();
        let text = std::fs::read_to_string(boxed.root.join(".100x/project.md")).expect("text");
        let names: Vec<&str> = Regex::new(r"(?m)^## (.+)$")
            .expect("heading")
            .captures_iter(&text)
            .map(|hit| hit.get(1).expect("name").as_str())
            .collect();
        let expected: Vec<&str> = SECTIONS.iter().map(|spec| spec.name).collect();
        assert_eq!(names, expected);
        assert_eq!(
            Regex::new(r"(?m)^## .+\n<!--")
                .expect("hint")
                .find_iter(&text)
                .count(),
            SECTIONS.len()
        );
        assert_eq!(
            std::fs::read_to_string(boxed.marker()).expect("marker"),
            PROMPT_MARKER_TEXT
        );
        let state = std::fs::read_to_string(boxed.root.join(".100x/STATE.md")).expect("state");
        assert!(state.contains("write the prompt in project.md"));
        assert!(state.contains("100x prompt check"));
    }

    #[test]
    fn check_names_every_section_still_the_template_and_exits_one() {
        let boxed = Box::new();
        boxed.init();
        let (code, out, _) = boxed.run(&["prompt", "check", "--json"]);
        assert_eq!(code, 1);
        let report: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(report["style"], json!("prompt"));
        let sections: Vec<&str> = report["problems"]
            .as_array()
            .expect("problems")
            .iter()
            .filter_map(|problem| problem.get("section"))
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            sections,
            [
                "Brief",
                "Goal",
                "Read first",
                "Rules",
                "Riskiest unknown",
                "Asks",
                "Scope",
                "Test material",
                "Do not",
                "Assumptions",
                "Must not break",
                "Properties",
                "Moment",
                "Judge focus"
            ]
        );
        let text = boxed.run(&["prompt", "check"]).1;
        assert!(text.contains("## Rules in project.md is still the template's hint. Write it."));
        assert!(text.contains(
            "## Read first in project.md is still the template's hint. Write it, or put \"none: <reason>\" under it."
        ));
        assert!(text.contains("references/prompt.md in the skill says how"));
    }

    #[test]
    fn a_finished_prompt_passes_in_any_line_ending_and_the_report_counts_it() {
        let ok_line =
            Regex::new(r"^prompt ok\. 13 written, 1 marked none, 3 asks").expect("pattern");
        for text in [PROMPT_MD.to_owned(), PROMPT_MD.replace('\n', "\r\n")] {
            let boxed = Box::new();
            boxed.set_project(&text);
            let (code, out, err) = boxed.run(&["prompt", "check", "--json"]);
            let report: Value = serde_json::from_str(&out).expect("json");
            assert_eq!(code, 0, "{err}{out}");
            assert_eq!(report["problems"], json!([]));
            assert_eq!(report["asks"], json!(3), "the dropped ask does not count");
            assert_eq!(
                report["none"],
                json!([{ "name": "Test material", "reason": "no outside files are needed" }])
            );
            assert!(
                ok_line.is_match(&boxed.run(&["prompt", "check"]).1),
                "{}",
                boxed.run(&["prompt", "check"]).1
            );
        }
    }

    #[test]
    fn a_section_may_say_none_only_where_nothing_can_answer_and_only_with_a_reason() {
        let boxed = Box::new();
        boxed.init();
        let read_first = |body: &str| boxed.check(&with_section("Read first", body));
        assert!(
            problems(&read_first(
                "none: an empty folder and a brief that names nothing"
            ))
            .is_empty()
        );
        for (body, wanted) in [
            ("none", "\"none\" and no reason"),
            ("none:", "\"none\" and no reason"),
            ("none: n/a", "says none for a reason that says nothing"),
            ("none: nothing", "a reason that says nothing"),
            ("none: no files", "a reason that says nothing"),
        ] {
            let found = problems(&read_first(body));
            assert!(found[0].contains(wanted), "{body}: {found:?}");
        }
        assert!(
            problems(&read_first(
                "none: an empty folder\n- but README.md names the glow"
            ))[0]
                .contains("starts with \"none:\" and goes on for more lines")
        );
        for name in [
            "Brief",
            "Goal",
            "Rules",
            "Riskiest unknown",
            "Scope",
            "Must not break",
            "Moment",
            "Judge focus",
        ] {
            assert_eq!(
                problems(&boxed.check(&with_section(name, "none: this one always applies"))),
                [format!("## {name} in project.md cannot be none. Write it.")],
                "{name}"
            );
        }
        let all = ["Read first", "Test material", "Do not", "Assumptions"]
            .iter()
            .fold(PROMPT_MD.to_owned(), |text, name| {
                with_section_of(&text, name, &format!("none: nothing for {name} here"))
            });
        let result = boxed.check(&all);
        assert!(problems(&result).is_empty(), "{:?}", problems(&result));
        let prose = with_section(
            "Goal",
            "None of the repos are public, so the tool reads them all and reports every export that nothing imports.",
        );
        assert!(
            problems(&boxed.check(&prose)).is_empty(),
            "a sentence that starts with None is a sentence"
        );
    }

    #[test]
    fn the_check_holds_what_has_the_wrong_shape_in_the_guides_own_numbers() {
        let boxed = Box::new();
        boxed.init();
        let shape = [
            (
                "Rules",
                "- Be good, not bad. Stop somewhere.",
                "## Rules in project.md has 1 line and needs at least 3. Write three to six rules, one per line.",
            ),
            (
                "Judge focus",
                "- Does it work?",
                "## Judge focus in project.md has 1 line and needs at least 2. Write two to six questions, one per line.",
            ),
            (
                "Riskiest unknown",
                "It might not work, so we stop.",
                "## Riskiest unknown in project.md has no question mark. Write the questions the first try answers",
            ),
        ];
        for (name, body, wanted) in shape {
            let found = problems(&boxed.check(&with_section(name, body)));
            assert!(found.join("\n").contains(wanted), "{name}: {found:?}");
        }
        let two = problems(&boxed.check(&with_section(
            "Asks",
            "- [x] 1. a thing that glows (evidence: shots/final)\n- [x] 2. its total shows (evidence: `npm test`, 3 passing)",
        )));
        assert!(two[0].starts_with(
            "## Asks in project.md has 2 asks that count and needs at least 3. List each as"
        ));
        let dropped = problems(&boxed.check(&with_section(
            "Asks",
            "- [~] 1. a (dropped: no)\n- [~] 2. b (dropped: no)\n- [~] 3. c (dropped: no)",
        )));
        assert!(dropped[0].starts_with("## Asks in project.md has no ask that counts, and dropped asks do not count. List each as"));
        assert!(
            problems(&boxed.check(&with_section(
                "Asks",
                "- [ ] 1. a\n- [ ] 2. b\n- [~] 3. c (dropped: no)\n- [ ] 4. d",
            )))
            .is_empty(),
            "three that count and one dropped"
        );
    }

    #[test]
    fn a_quotation_and_a_subheading_are_not_a_sections_own_lines() {
        let boxed = Box::new();
        boxed.init();
        let rules = "- A, not b. Stop here.\n- C, not d. Stop there.\n- E, not f. Stop now.";
        let quoted = problems(&boxed.check(&with_section("Rules", &format!("```\n{rules}\n```"))));
        assert!(
            quoted[0].starts_with("## Rules in project.md has 0 lines and needs at least 3 (lines in a code fence are a quotation and subheadings are titles, so they do not count). Write three to six rules"),
            "{quoted:?}"
        );
        let titled = problems(&boxed.check(&with_section(
            "Rules",
            "### Code\n- A, not b. Stop here.\n### Docs\n- C, not d. Stop there.",
        )));
        assert!(
            titled[0].contains("has 2 lines and needs at least 3 (lines in a code fence"),
            "{titled:?}"
        );
        let indented = problems(&boxed.check(&with_section(
            "Rules",
            "  ### Code\n  ### Docs\n  ### Tests",
        )));
        assert!(indented[0].contains("has 0 lines and needs at least 3"));
        assert!(problems(&boxed.check(&with_section(
            "Rules",
            "### Code\n- A, not b. Stop here.\n- C, not d. Stop there.\n### Docs\n- E, not f. Stop now.",
        )))
        .is_empty());
        let asked = problems(&boxed.check(&with_section(
            "Riskiest unknown",
            "It might not work, so we stop.\n```\nDoes it work?\n```",
        )));
        assert!(
            asked[0].contains("has no question mark"),
            "a question in a quotation is not the writer's"
        );
    }

    #[test]
    fn a_heading_counts_once_the_extra_sections_included() {
        let boxed = Box::new();
        boxed.init();
        assert_eq!(
            problems(&boxed.check(&format!("{PROMPT_MD}\n## Rules\n- one\n- two\n- three\n"))),
            ["## Rules is in project.md twice. Keep one."]
        );
        for extra in ["Stack and run", "Modifiers", "Pre-flight"] {
            assert_eq!(
                problems(&boxed.check(&format!(
                    "{PROMPT_MD}\n## {extra}\none\n\n## {extra}\ntwo\n"
                ))),
                [format!("## {extra} is in project.md twice. Keep one.")],
                "{extra}"
            );
        }
        assert!(
            problems(&boxed.check(&format!("{PROMPT_MD}\n## Stack and run\nnode\n"))).is_empty()
        );
    }

    #[test]
    fn a_fence_or_a_comment_that_never_closes_is_named() {
        let boxed = Box::new();
        boxed.init();
        let lines = PROMPT_MD.split('\n').count();
        for text in [
            format!("{PROMPT_MD}\n```\n## Rules\n- x\n"),
            format!("{PROMPT_MD}\n~~~~\n~~~\n## Rules\n~~~\n"),
        ] {
            let result = boxed.check(&text);
            let file: Vec<String> = problems(&result)
                .into_iter()
                .filter(|message| message.starts_with("A code fence"))
                .collect();
            assert_eq!(file.len(), 1, "{file:?}");
            assert!(file[0].contains(&format!("opens on line {} of project.md", lines + 1)));
        }
        let comment = boxed.check(&format!(
            "{PROMPT_MD}\n<!-- a note that is never closed\n## Rules\n- x\n"
        ));
        assert!(
            problems(&comment)
                .iter()
                .any(|message| message.starts_with("A comment"))
        );
    }

    #[test]
    fn a_run_is_held_to_the_prompt_by_the_file_init_wrote_and_nothing_in_project_md() {
        let boxed = Box::new();
        boxed.set_project(PROMPT_MD);
        assert_eq!(
            serde_json::from_str::<Value>(&boxed.run(&["prompt", "check", "--json"]).1)
                .expect("json")["style"],
            json!("prompt"),
            "the marker holds the run, whatever project.md holds"
        );
        std::fs::write(boxed.marker(), "banana").expect("marker");
        assert_eq!(
            serde_json::from_str::<Value>(&boxed.run(&["prompt", "check", "--json"]).1)
                .expect("json")["style"],
            json!("prompt")
        );

        let old = Box::new();
        old.init();
        assert_eq!(old.run(&["log", "--start", "first-1"]).0, 0);
        std::fs::remove_file(old.marker()).expect("marker");
        std::fs::write(old.root.join(".100x/project.md"), PROMPT_MD).expect("project.md");
        let older = old.run(&["prompt", "check"]);
        assert_eq!(older.0, 0);
        assert!(older.1.contains("from before the prompt step"));
        let lookalike = format!(
            "{PROMPT_MD}\n## Scope of work\nThe old plan.\n\n## Rules for contributors\nBe kind.\n\n<!-- ## Read first -->\n\n```\n## Do not\n```\n"
        );
        std::fs::write(old.root.join(".100x/project.md"), lookalike).expect("project.md");
        assert_eq!(
            serde_json::from_str::<Value>(&old.run(&["prompt", "check", "--json"]).1)
                .expect("json")["style"],
            json!("older"),
            "headings an old file happens to have do not make it a prompt"
        );
        assert_eq!(old.run(&["init", "--no-git"]).0, 0);
        assert!(
            !old.marker().exists(),
            "never stamps a run that began before the prompt step"
        );

        let mock = Box::new();
        mock.init();
        assert_eq!(mock.run(&["prompt", "check"]).0, 1);
        assert_eq!(mock.run(&["run", "set", "mode", "mockup"]).0, 0);
        let result = mock.run(&["prompt", "check"]);
        assert_eq!(result.0, 0);
        assert!(result.1.contains("A mockup does not need the prompt"));
    }

    #[test]
    fn a_run_that_starts_now_is_stamped_even_over_an_older_project_md() {
        let boxed = Box::new();
        boxed.set_project(PROJECT_MD);
        std::fs::remove_file(boxed.marker()).expect("marker");
        assert_eq!(boxed.run(&["prompt", "check"]).0, 0, "before init: older");
        assert_eq!(boxed.run(&["init", "--no-git"]).0, 0);
        assert!(
            boxed.marker().exists(),
            "no run is here, so this init starts one"
        );
        let result = boxed.run(&["prompt", "check"]);
        assert_eq!(result.0, 1);
        assert!(result.1.contains("## Goal is missing in project.md"));
        assert_eq!(
            std::fs::read_to_string(boxed.root.join(".100x/project.md")).expect("text"),
            PROJECT_MD,
            "init never overwrites project.md"
        );
    }

    #[test]
    fn show_prints_the_prompt_as_the_first_message_of_a_chat() {
        let boxed = Box::new();
        boxed.set_project(PROMPT_MD);
        let (code, out, err) = boxed.run(&["prompt", "show"]);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with("Make a thing that glows and shows its total"));
        let order = [
            "\nWHERE\n",
            "\nREAD FIRST\n",
            "\nRULES\n",
            "\nRISKIEST UNKNOWN\n",
            "\nASKS\n",
            "\nSCOPE\n",
            "\nDO NOT\n",
            "\nCHOICES ALREADY MADE\n",
            "\nMUST NOT BREAK\n",
            "\nMOMENT\n",
            "\nJUDGE FOCUS\n",
        ]
        .iter()
        .map(|heading| out.find(heading).expect(heading))
        .collect::<Vec<_>>();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
        assert!(
            !out.contains("TEST MATERIAL"),
            "a section that says none is left out"
        );
        assert!(out.contains("\n1. a thing that glows"), "{out}");
        assert!(!out.contains("[ ]"));
        assert!(!out.contains("(evidence:"));
        assert!(out.contains("Work in "));
        assert!(out.contains("It is not a git repository yet. Commit locally and often."));
        assert!(!out.contains("THE OWNER'S WORDS"));
    }

    #[test]
    fn show_leaves_the_asks_as_written_except_for_the_box_and_the_closing_note() {
        let asks = [
            "- [ ] 1. keep it under 2 MB (roughly) (evidence: a file under (2 MB))",
            "- [x] 2. closed ask (evidence: `npm test`, 3 passing)",
            "2.5 seconds is the limit for a start.",
            "   - [ ] 2a. a nested ask (evidence: x)",
            "- [~] 3. dropped ask (dropped: out of scope)",
            "- [ ] 4. fix the parser (evidence: tests pass) and keep (legacy mode)",
            "- [ ] 5. last ask",
            "- [x] 6. two notes in a row (evidence: the first) (evidence: the second)",
            "",
            "```",
            "- [ ] 8. a quoted ask (evidence: nowhere)",
            "- [~] 9. a quoted dropped ask (dropped: no)",
            "```",
        ]
        .join("\n");
        let boxed = Box::new();
        boxed.set_project(&with_section("Asks", &asks));
        let out = boxed.run(&["prompt", "show"]).1;
        let want = [
            "ASKS",
            "1. keep it under 2 MB (roughly)",
            "2. closed ask",
            "2.5 seconds is the limit for a start.",
            "   2a. a nested ask",
            "4. fix the parser (evidence: tests pass) and keep (legacy mode)",
            "5. last ask",
            "6. two notes in a row",
            "",
            "```",
            "- [ ] 8. a quoted ask (evidence: nowhere)",
            "- [~] 9. a quoted dropped ask (dropped: no)",
            "```",
        ]
        .join("\n");
        assert!(out.contains(&format!("\n{want}\n\nSCOPE\n")), "{out}");
        assert!(!out.contains("dropped ask (dropped: out"));
    }

    #[test]
    fn show_says_where_the_other_chat_works_adds_the_brief_and_writes_a_file() {
        let boxed = Box::new();
        boxed.set_project(PROMPT_MD);
        let folder = resolved(&boxed.root, Path::new("/work/dead-exports"));
        let where_ = boxed.run(&[
            "prompt",
            "show",
            "--where",
            "/work/dead-exports",
            "--with-brief",
        ]);
        assert!(
            where_.1.contains(&format!(
                "\nWHERE\nWork in {}. Commit locally and often.",
                folder.display()
            )),
            "{}",
            where_.1
        );
        assert!(
            where_
                .1
                .contains("\nTHE OWNER'S WORDS\nMake a thing that glows.")
        );
        let file = boxed.temp.path().join("out/prompt.txt");
        let wrote = boxed.run(&["prompt", "show", "--out", file.to_str().expect("path")]);
        assert!(
            Regex::new(r"^prompt .*prompt\.txt \(\d+ lines\)")
                .expect("pattern")
                .is_match(&wrote.1),
            "{}",
            wrote.1
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("file"),
            boxed.run(&["prompt"]).1
        );
    }

    #[test]
    fn an_empty_out_prints_and_an_empty_where_keeps_the_git_state() {
        let boxed = Box::new();
        boxed.set_project(PROMPT_MD);
        let plain = boxed.run(&["prompt", "show"]);
        assert_eq!(plain.0, 0, "{}", plain.2);
        let (code, out, err) = boxed.run(&["prompt", "show", "--out", ""]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, plain.1);
        let (code, out, err) = boxed.run(&["prompt", "show", "--where", ""]);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, plain.1);
        assert!(out.contains("It is not a git repository yet."), "{out}");
    }

    #[test]
    fn a_relative_where_starts_at_the_project_folder_even_from_a_folder_inside_it() {
        let boxed = Box::new();
        boxed.set_project(PROMPT_MD);
        let deep = boxed.root.join("src/deep");
        std::fs::create_dir_all(&deep).expect("deep");
        let (code, out, _) = run_in(
            &deep,
            &boxed.global,
            &["prompt", "show", "--where", "elsewhere"],
        );
        assert_eq!(code, 0);
        assert!(out.contains(&format!(
            "\nWork in {}. Commit locally",
            boxed.root.join("elsewhere").display()
        )));
        assert!(!out.contains("src/deep"));
    }

    #[test]
    fn show_refuses_an_unfinished_prompt_and_notes_one_that_never_had_one() {
        let boxed = Box::new();
        boxed.init();
        let refused = boxed.run(&["prompt", "show"]);
        assert_eq!(refused.0, 1);
        assert_eq!(refused.1, "", "nothing to paste");
        assert!(refused.2.contains(
            "The prompt is not finished, so there is nothing to export yet.\n- ## Brief in project.md is still the template's hint"
        ));
        assert!(refused.2.contains("Fix these, then run this again."));
        std::fs::write(
            boxed.root.join(".100x/project.md"),
            with_section("Goal", ""),
        )
        .expect("project.md");
        assert_eq!(
            boxed.run(&["prompt", "show"]).0,
            1,
            "an empty goal is refused too"
        );
        std::fs::remove_file(boxed.marker()).expect("marker");
        std::fs::write(boxed.root.join(".100x/project.md"), PROMPT_MD).expect("project.md");
        let older = boxed.run(&["prompt", "show"]);
        assert_eq!(older.0, 0);
        assert!(
            older
                .2
                .contains("note. This project.md is from before the prompt step")
        );
        std::fs::write(
            boxed.root.join(".100x/project.md"),
            with_section("Asks", "- [~] 1. a (dropped: no)\n- [~] 2. b (dropped: no)"),
        )
        .expect("project.md");
        assert!(!boxed.run(&["prompt", "show"]).1.contains("ASKS"));
        assert_eq!(boxed.run(&["run", "set", "mode", "mockup"]).0, 0);
        let mock = boxed.run(&["prompt", "show"]);
        assert_eq!(mock.0, 0);
        assert!(mock.2.contains("note. A mockup has no prompt"));
    }

    #[test]
    fn show_lists_the_number_phrases_that_would_change_a_run_with_their_line() {
        let text = with_section(
            "Goal",
            "Report the totals of a thing that glows, and keep the page up overnight, in 3 versions of one screen.",
        );
        let text = with_section_of(
            &text,
            "Scope",
            "In: one screen, for 10 hours of play. Out: a mockup, wrap up mode.",
        );
        let text = with_section_of(
            &text,
            "Judge focus",
            "- status of the glow after a reload?\n- Does it glow in the first second?",
        );
        let boxed = Box::new();
        boxed.set_project(&text);
        let (code, out, err) = boxed.run(&["prompt", "show"]);
        assert_eq!(code, 0);
        assert!(out.starts_with("Report the totals"));
        assert!(err.contains("Line 1 has \"3 versions\". After the skill name, that turns on several versions of the idea."), "{err}");
        let line = out
            .split('\n')
            .position(|line| line.contains("for 10 hours"))
            .expect("line")
            + 1;
        assert!(
            err.contains(&format!("Line {line} has \"for 10 hours\". ")),
            "{err}"
        );
        for word in ["Report", "overnight", "mockup", "wrap up", "status"] {
            assert!(!err.contains(&format!("has \"{word}\"")), "{word}: {err}");
        }
    }

    #[test]
    fn prompt_says_what_to_do_when_the_word_is_wrong_or_a_flag_belongs_to_the_other() {
        let boxed = Box::new();
        assert!(
            boxed
                .run(&["prompt"])
                .2
                .contains("No .100x folder found here")
        );
        boxed.init();
        assert!(
            boxed
                .run(&["prompt", "nope"])
                .2
                .contains("unknown prompt command \"nope\". Use show or check.")
        );
        assert!(
            boxed
                .run(&["prompt", "show", "--json"])
                .2
                .contains("--json is for `100x prompt check`, not show.")
        );
        assert!(
            boxed
                .run(&["prompt", "check", "--out", "x.txt"])
                .2
                .contains("--out is for `100x prompt show`, not check.")
        );
        assert!(
            boxed
                .run(&["prompt", "check", "--where", "x"])
                .2
                .contains("--where is for `100x prompt show`, not check.")
        );
        std::fs::remove_file(boxed.root.join(".100x/project.md")).expect("project.md");
        assert!(
            boxed
                .run(&["prompt", "check"])
                .2
                .contains("There is no .100x/project.md here.")
        );
    }

    #[test]
    fn the_export_is_built_once_so_the_reader_and_the_command_agree() {
        let boxed = Box::new();
        boxed.set_project(PROMPT_MD);
        let where_ = resolved(&boxed.root, Path::new("/work/x"));
        let rendered = render_prompt(&boxed.root, false, Some(&where_));
        assert_eq!(
            rendered.text,
            boxed
                .run(&["prompt", "show", "--where", where_.to_str().expect("path")])
                .1
        );
        assert!(rendered.notes.is_empty());
    }

    #[test]
    fn both_prompts_the_guide_shows_pass_the_check_so_the_guide_cannot_teach_one_it_refuses() {
        let guide = crate::embedded::reference("prompt-example").expect("prompt-example");
        let blocks: Vec<String> = Regex::new(r"(?s)```markdown\n(.*?)\n```")
            .expect("fence")
            .captures_iter(&guide)
            .map(|hit| format!("{}\n", hit.get(1).expect("body").as_str()))
            .collect();
        assert_eq!(blocks.len(), 2);
        for (index, example) in blocks.iter().enumerate() {
            let boxed = Box::new();
            boxed.set_project(example);
            let (code, out, err) = boxed.run(&["prompt", "check", "--json"]);
            assert_eq!(code, 0, "example {}: {out}{err}", index + 1);
            let report: Value = serde_json::from_str(&out).expect("json");
            assert!(report["asks"].as_u64().unwrap_or(0) >= 6);
            assert_eq!(report["problems"], json!([]));
            let shown = boxed.run(&["prompt", "show"]);
            assert_eq!(shown.0, 0);
            assert_eq!(shown.2, "", "example {} carries no mode word", index + 1);
        }
    }

    #[test]
    fn written_section_leaves_out_a_bare_none_but_keeps_one_that_goes_on() {
        assert_eq!(
            written_section("## Test material\nnone\n", "Test material"),
            ""
        );
        assert_eq!(
            written_section(
                "## Test material\nnone: no files\nbut one: a.txt\n",
                "Test material"
            ),
            "none: no files\nbut one: a.txt"
        );
    }
}
