// Modified for Distill by Samuel Fajreldines, 2026.
//! The reduction pipeline, as one function, so "flags off is today's bytes" is a
//! property a test can check instead of a promise.
//!
//! Three stages, cheapest first, each one refusing to act when it has nothing to
//! gain:
//!
//! 1. **read reuse** — bytes identical to something already sent become a pointer;
//! 2. **crushers** — deterministic transforms (ANSI/progress/class), with the
//!    lossy progress, class and blob-placeholder cases stored before the
//!    reduced body is accepted;
//! 3. **importance extraction** — lossy, so the original is stored first and the
//!    marker names it, and only after the literal gate agrees.
//!
//! The cheap-model compression is deliberately **not** here: it costs a network
//! call and belongs to the caller, which has the client and the flags. This
//! function is what runs before any model is even considered, and it is what the
//! fixture tests drive.

use distill_workspace::jev::crushers;
use distill_workspace::jev::flags::JevLever;
use distill_workspace::jev::reduce;
use distill_workspace::jev::retention;

/// Blob placeholders must save at least this much: less does not pay for the
/// stored-original footer.
const BLOB_MIN_SAVING_BYTES: usize = 1_024;

/// The flags this pipeline reads, resolved once by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaneFlags {
    pub crushers: bool,
    pub importance: bool,
    pub read_reuse: bool,
    /// Whether the main model has `ask_stored_output`: an elision footer
    /// names it only then.
    pub ask_stored_output: bool,
}

impl LaneFlags {
    /// Every lane off: the pipeline must then return the input untouched.
    pub const fn off() -> Self {
        Self {
            crushers: false,
            importance: false,
            read_reuse: false,
            ask_stored_output: false,
        }
    }
}

/// The footer of a lossy stage whose original `stored` was stored at
/// `handle`. It names `ask_stored_output` only when the model has the tool, it
/// accepts this path and it can answer about these lines, as the utility
/// selection footers do.
fn elided_footer(handle: &str, stored: &str, ask: bool) -> String {
    if ask
        && crate::stored_output_ask::is_stored_original(handle)
        && crate::stored_output_ask::answers_by_line(stored)
    {
        format!(
            "[full output stored at {handle} — ask_stored_output with that path answers a question about the elided lines; read the file only for exact text]"
        )
    } else {
        format!("[full output stored at {handle} — read that file for the elided lines]")
    }
}

/// One stage's outcome, for the decision record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneRecord {
    /// The lever this record belongs to, so the caller records it without
    /// re-deriving the lane from its name.
    pub lever: JevLever,
    pub lane: &'static str,
    pub decision: &'static str,
    pub detail: String,
}

/// What the pipeline did to one payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneOutcome {
    pub body: String,
    pub records: Vec<LaneRecord>,
    /// Where the original was stored, when a lossy stage ran.
    pub store_handle: Option<String>,
    /// The document verdict this run decided on. The caller needs it for its own
    /// lanes, and taking it from here keeps one decision, not two.
    pub is_document: bool,
}

impl LaneOutcome {
    /// Fraction of the payload's bytes the pipeline removed.
    pub fn saved_fraction(&self, original: &str) -> f64 {
        if original.is_empty() {
            return 0.0;
        }
        1.0 - (self.body.len() as f64 / original.len() as f64)
    }
}

/// The states the read-reuse stage needs: "have these bytes been sent already?"
pub enum ReuseAnswer {
    /// First time: the caller remembers it, nothing changes.
    First,
    /// Already sent from this call: the payload becomes a pointer.
    Seen(String),
}

/// Where a lossy stage puts the original. `None` means the store refused, and
/// then the lossy stage must not run at all.
pub type Store = dyn Fn(&str) -> Option<String>;

/// The caller's own size threshold for each stage that has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneLimits {
    /// Below this the crushers are not worth the scan.
    pub crushers_bytes: usize,
    pub reuse_bytes: usize,
    pub importance_bytes: usize,
}

/// The part of a Bun test result that can be stated without a model.
///
/// The parser is intentionally stricter than the exit code: a zero exit is not
/// enough to prove that the run was complete or that no tests were skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BunTestStatus {
    pub tests: usize,
    pub files: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub todo: usize,
    pub expectations: Option<usize>,
}

impl BunTestStatus {
    /// A short, source-backed result. The handle is supplied by the caller so
    /// replacing the body never makes the original unavailable.
    pub fn render(&self, command: &str, handle: &str) -> String {
        let expectations = self
            .expectations
            .map_or(String::new(), |count| format!("\nexpectations: {count}"));
        format!(
            "bun test: PASS\ncommand: {command}\nexit: 0\ntests: {}\nfiles: {}\npassed: {}\nfailed: {}\nskipped: {}\ntodo: {}{expectations}\nfull output stored at {handle}",
            self.tests, self.files, self.passed, self.failed, self.skipped, self.todo,
        )
    }
}

/// Parses a complete successful `bun test` result from typed shell metadata.
///
/// This is deliberately a zero-generation path. It refuses truncated,
/// timed-out, signalled, failed, empty, skipped, todo, or incomplete runs; the
/// caller then keeps the recoverable source or uses a guarded task instead.
pub fn bun_test_status(
    command: &str,
    text: &str,
    exit_code: i32,
    truncated: bool,
    timed_out: bool,
    signal: Option<&str>,
) -> Option<BunTestStatus> {
    if exit_code != 0 || truncated || timed_out || signal.is_some() || !is_bun_test_command(command)
    {
        return None;
    }
    let lowered = text.to_ascii_lowercase();
    if [
        "not run",
        "incomplete",
        "timed out",
        "timeout",
        "no tests found",
    ]
    .iter()
    .any(|marker| lowered.contains(marker))
    {
        return None;
    }

    let mut passed = None;
    let mut failed = None;
    let mut skipped = None;
    let mut todo = None;
    let mut expectations = None;
    let mut tests = None;
    let mut files = None;

    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if let Some((count, label)) = summary_count(&tokens) {
            match label {
                "pass" | "passed" => {
                    if passed.replace(count).is_some() {
                        return None;
                    }
                }
                "fail" | "failed" => {
                    if failed.replace(count).is_some() {
                        return None;
                    }
                }
                "skip" | "skipped" => {
                    if skipped.replace(count).is_some() {
                        return None;
                    }
                }
                "todo" => {
                    if todo.replace(count).is_some() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        if let Some(count) = count_before_label(&tokens, "expect()") {
            if expectations.replace(count).is_some() {
                return None;
            }
        }
        if let Some((test_count, file_count)) = ran_counts(&tokens) {
            if tests.replace(test_count).is_some() || files.replace(file_count).is_some() {
                return None;
            }
        }
    }

    let has_unaccounted_skip_marker = text.lines().any(|line| {
        let lowered = line.to_ascii_lowercase();
        lowered
            .split(|character: char| !character.is_ascii_alphanumeric())
            .any(|token| matches!(token, "skip" | "skipped" | "todo"))
    });
    if skipped.is_none() && has_unaccounted_skip_marker {
        return None;
    }

    let (Some(passed), Some(failed), Some(tests), Some(files)) = (passed, failed, tests, files)
    else {
        return None;
    };
    // Bun 1.3 omits a zero skip/todo counter from a successful run.  The
    // recognized executable plus a complete `Ran ... tests across ... files`
    // summary and a closed pass/fail count make that omission safe to fill in;
    // arbitrary output never gets the same inference.
    let skipped = skipped.unwrap_or(0);
    let todo = todo.unwrap_or(0);
    if tests == 0
        || files == 0
        || failed != 0
        || skipped != 0
        || todo != 0
        || passed != tests
        || passed
            .checked_add(failed)
            .and_then(|value| value.checked_add(skipped))
            .and_then(|value| value.checked_add(todo))
            != Some(tests)
    {
        return None;
    }
    Some(BunTestStatus {
        tests,
        files,
        passed,
        failed,
        skipped,
        todo,
        expectations,
    })
}

fn is_bun_test_command(command: &str) -> bool {
    // This shortcut is safe only for one direct invocation. Shell composition,
    // redirection, or line continuations can append another result whose
    // counters would otherwise be mistaken for this run.
    if command
        .chars()
        .any(|character| matches!(character, ';' | '|' | '&' | '\n' | '\r' | '<' | '>'))
    {
        return false;
    }
    let tokens: Vec<String> = command
        .split_whitespace()
        .map(|token| {
            token
                .trim_matches(|ch: char| matches!(ch, '\'' | '"' | '`'))
                .to_ascii_lowercase()
        })
        .collect();
    let Some(token) = tokens.first() else {
        return false;
    };
    let executable = token.rsplit('/').next().unwrap_or(token);
    executable == "bun" && tokens.get(1).is_some_and(|next| next == "test")
}

fn normalized_word(token: &str) -> &str {
    token.trim_matches(|ch: char| !ch.is_ascii_alphabetic() && ch != '(' && ch != ')')
}

fn count_token(token: &str) -> Option<usize> {
    token
        .trim_matches(|ch: char| !ch.is_ascii_digit())
        .replace(',', "")
        .parse()
        .ok()
}

fn summary_count<'a>(tokens: &[&'a str]) -> Option<(usize, &'a str)> {
    let first = tokens.first().and_then(|token| count_token(token));
    let second = tokens.get(1).map(|token| normalized_word(token));
    if let (Some(count), Some(label)) = (first, second)
        && matches!(
            label,
            "pass"
                | "passed"
                | "passing"
                | "fail"
                | "failed"
                | "failing"
                | "skip"
                | "skipped"
                | "pending"
                | "todo"
        )
    {
        return Some((count, label));
    }
    let first_word = tokens.first().map(|token| normalized_word(token));
    let second_count = tokens.get(1).and_then(|token| count_token(token));
    if let (Some(label), Some(count)) = (first_word, second_count)
        && matches!(
            label,
            "pass"
                | "passed"
                | "passing"
                | "fail"
                | "failed"
                | "failing"
                | "skip"
                | "skipped"
                | "pending"
                | "todo"
        )
    {
        return Some((count, label));
    }
    None
}

/// Lines that a tool-result consumer must not lose when it accepts an
/// extractive answer. These are deliberately source lines, not facts inferred
/// from them, so a worker cannot turn a failed run into a successful one.
///
/// Only diagnostic forms count: failure words, `TypeError:`-style labels,
/// pytest `E` lines, TAP `not ok`, exit and timeout phrases, and test
/// summaries. Common English words (`not`, `run`, `out`, `expected`, `todo`)
/// are not markers: they made prose, test code and grep listings mostly
/// "required", so those results were never narrowed.
pub fn required_tool_evidence(text: &str) -> Vec<String> {
    let mut required = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let trimmed = line.trim();
        let lowered = trimmed.to_ascii_lowercase();
        let tokens: Vec<&str> = lowered
            .split(|character: char| !character.is_ascii_alphanumeric())
            .filter(|token| !token.is_empty())
            .collect();
        let is_failure_or_detail = [
            "error",
            "fail",
            "failed",
            "failure",
            "failures",
            "panic",
            "panicked",
            "incomplete",
            "timeout",
            "skipped",
            "fatal",
            "traceback",
            "denied",
            "exception",
        ]
        .iter()
        .any(|marker| tokens.contains(marker))
            // `TypeError: x`, `AssertionError: expected 1 to equal 2`.
            || lowered
                .split_whitespace()
                .any(|word| word.ends_with("error:") || word.ends_with("exception:"))
            // A pytest failure detail line, and a TAP failure.
            || line.starts_with("E   ")
            || lowered.starts_with("not ok")
            || [
                "timed out",
                "not found",
                "no such file",
                "out of memory",
                "exit code",
                "exit status",
                "exited with",
            ]
            .iter()
            .any(|phrase| lowered.contains(phrase));
        let is_summary = summary_count(&trimmed.split_whitespace().collect::<Vec<_>>()).is_some()
            || lowered.contains("test result")
            || lowered.trim_start().starts_with("ran ")
            || lowered.contains("tests passed")
            || matches!(lowered.trim(), "pass" | "passed" | "success" | "ok");
        // Keep every distinct mandatory line, in source order.  In particular,
        // a first `0 failed` line cannot hide a later failure or skip line.  A
        // long set of distinct lines is intentionally allowed to defer when it
        // cannot fit the bounded source slice.
        if (is_failure_or_detail || is_summary)
            && !required.iter().any(|existing| existing == trimmed)
        {
            required.push(trimmed.to_owned());
        }
    }
    if required.is_empty()
        && let Some(line) = text.lines().find(|line| !line.trim().is_empty())
    {
        required.push(line.trim().to_owned());
    }
    required
}

/// Split source into paragraph units, falling back to non-empty line units when
/// one paragraph exceeds the request cap.
pub fn source_units(text: &str, cap: usize) -> Vec<String> {
    let paragraphs: Vec<&str> = text
        .split("\n\n")
        .map(str::trim)
        .filter(|unit| !unit.is_empty())
        .collect();
    let mut units = Vec::new();
    for paragraph in paragraphs {
        if paragraph.len() <= cap {
            units.push(paragraph.to_owned());
        } else {
            units.extend(
                paragraph
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_owned),
            );
        }
    }
    units
}

/// Select a bounded, deterministic source slice for an extractive task.
/// Required status/error lines are admitted first, then the head and tail and
/// other marker-bearing lines in source order. If the required evidence cannot
/// fit, no model call is safe and the caller keeps the original bytes.
pub fn bounded_tool_evidence(text: &str, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 || text.is_empty() {
        return None;
    }
    if text.len() <= max_bytes {
        return Some(text.to_owned());
    }

    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let required = required_tool_evidence(text);
    let mut selected: Vec<usize> = Vec::new();
    let mut used = 0usize;
    let mut add = |index: usize| -> bool {
        if selected.contains(&index) {
            return true;
        }
        let line = lines[index];
        let extra = line.len().saturating_add(usize::from(!selected.is_empty()));
        if used.saturating_add(extra) > max_bytes {
            return false;
        }
        selected.push(index);
        used = used.saturating_add(extra);
        true
    };

    for required_line in &required {
        let Some(index) = lines.iter().position(|line| line.trim() == required_line) else {
            return None;
        };
        if !add(index) {
            return None;
        }
    }

    let is_marker = |line: &str| {
        let line = line.to_ascii_lowercase();
        [
            "error",
            "failed",
            "failure",
            "panic",
            "assert",
            "expected",
            "skip",
            "todo",
            "pending",
            "incomplete",
            "timeout",
            "ran ",
            "passed",
            "passing",
            "failing",
            "warning",
        ]
        .iter()
        .any(|marker| line.contains(marker))
    };
    let mut candidates = Vec::new();
    candidates.extend(0..lines.len().min(2));
    candidates.extend(lines.len().saturating_sub(2)..lines.len());
    candidates.extend(
        lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| is_marker(line).then_some(index)),
    );
    candidates.sort_unstable();
    candidates.dedup();
    for index in candidates {
        let _ = add(index);
    }
    if selected.is_empty() {
        return None;
    }
    selected.sort_unstable();
    Some(
        selected
            .into_iter()
            .map(|index| lines[index])
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn count_before_label(tokens: &[&str], label: &str) -> Option<usize> {
    tokens.iter().enumerate().find_map(|(index, token)| {
        (normalized_word(token) == label).then(|| {
            index
                .checked_sub(1)
                .and_then(|previous| tokens.get(previous))
                .and_then(|token| count_token(token))
        })
    })?
}

fn ran_counts(tokens: &[&str]) -> Option<(usize, usize)> {
    let ran = tokens
        .iter()
        .position(|token| normalized_word(token).eq_ignore_ascii_case("ran"))?;
    let tests_index = (ran + 1..tokens.len())
        .find(|index| matches!(normalized_word(tokens[*index]), "test" | "tests"))?;
    let test_count = (ran + 1..tests_index)
        .rev()
        .find_map(|index| count_token(tokens[index]))?;
    let across = (tests_index + 1..tokens.len())
        .find(|index| normalized_word(tokens[*index]).eq_ignore_ascii_case("across"))?;
    let files_index = (across + 1..tokens.len())
        .find(|index| matches!(normalized_word(tokens[*index]), "file" | "files"))?;
    let file_count = (across + 1..files_index)
        .rev()
        .find_map(|index| count_token(tokens[index]))?;
    Some((test_count, file_count))
}

/// Runs the pipeline. `reuse` is asked only when the flag is on and the payload
/// is big enough to be worth a lookup; `store` is called only when a lossy stage
/// is about to lose something.
///
/// Two guards sit in front of every rewriting stage, and both are decided here
/// so the live path and the tests cannot disagree about them:
///
/// - an exact-output call passes through untouched, because its payload is
///   line-addressed and the reader asked for the bytes;
/// - a document passes through the rewriting stages untouched, because there the
///   output *is* the answer and cutting a hole in it leaves something that still
///   looks complete.
pub fn reduce_payload(
    tool: &str,
    tool_command: &str,
    text: &str,
    flags: LaneFlags,
    limits: LaneLimits,
    reuse: &mut dyn FnMut(&str) -> ReuseAnswer,
    store: &Store,
) -> LaneOutcome {
    let mut records = Vec::new();
    let mut store_handle = None;
    let is_document = retention::looks_structured(tool_command, text);

    // The exact-output guard: the bytes are the answer, so nothing runs on them.
    // It must precede read reuse too: replacing an exact result with a pointer is
    // still a rewrite of a line-addressed answer.
    if crushers::is_exact_output(tool, tool_command) {
        records.push(LaneRecord {
            lever: JevLever::ECrushers,
            lane: "e_crushers",
            decision: "keep",
            detail: "the exact-output guard kept the bytes: this payload is \
                     line-addressed and the reader asked for it"
                .to_owned(),
        });
        return LaneOutcome {
            body: text.to_owned(),
            records,
            store_handle: None,
            is_document,
        };
    }

    // 1. Read reuse: identical bytes are already in the conversation.
    if flags.read_reuse && text.len() >= limits.reuse_bytes {
        let hash = reduce::content_hash(text);
        if let ReuseAnswer::Seen(first_at) = reuse(&hash) {
            records.push(LaneRecord {
                lever: JevLever::EReadReuse,
                lane: "e_read_reuse",
                decision: "reuse",
                detail: format!(
                    "{} bytes already in this conversation from {first_at} (sha {hash})",
                    text.len()
                ),
            });
            return LaneOutcome {
                body: reduce::reuse_note(&hash, &first_at, text.len()),
                records,
                store_handle: None,
                is_document,
            };
        }
    }

    let mut body = text.to_owned();

    // 2. The deterministic crushers. Most are content-preserving, but a
    //    recognisable progress bar deliberately drops intermediate frames. The
    //    latter stores the original before accepting the smaller body; a
    //    diagnostic frame that is not recognisably progress is never collapsed.
    if flags.crushers && !is_document && body.len() >= limits.crushers_bytes {
        let (cleaned, applied) = crushers::preclean(&body);
        if !applied.is_empty() && cleaned.len() < body.len() {
            if reduce::preserves_literals(&body, &cleaned) {
                records.push(LaneRecord {
                    lever: JevLever::ECrushers,
                    lane: "e_crushers",
                    decision: "crush",
                    detail: format!(
                        "{} bytes -> {} bytes via {}",
                        body.len(),
                        cleaned.len(),
                        applied.join("+")
                    ),
                });
                body = cleaned;
            } else if applied.contains(&"progress_bar_crusher") {
                if let Some(handle) = store(&body) {
                    records.push(LaneRecord {
                        lever: JevLever::ECrushers,
                        lane: "e_crushers",
                        decision: "crush",
                        detail: format!(
                            "{} bytes -> {} bytes via {}; raw output stored at {handle}",
                            body.len(),
                            cleaned.len(),
                            applied.join("+")
                        ),
                    });
                    body = format!(
                        "{}\n[raw output stored at {handle} — read that file for the collapsed progress frames]",
                        cleaned.trim_end()
                    );
                    store_handle = Some(handle);
                } else {
                    records.push(LaneRecord {
                        lever: JevLever::ECrushers,
                        lane: "e_crushers",
                        decision: "keep",
                        detail: "the progress crusher would lose intermediate frames, but the store refused the original; keeping today's bytes".to_owned(),
                    });
                }
            } else {
                records.push(LaneRecord {
                    lever: JevLever::ECrushers,
                    lane: "e_crushers",
                    decision: "keep",
                    detail: format!(
                        "the crushers would have dropped {} literal(s); keeping today's bytes",
                        reduce::lost_literals(&body, &cleaned).len()
                    ),
                });
            }
        }

        // Stack, test and HTML crushers drop lines that can carry literals
        // (register dumps, banners); accepted only with the original stored.
        let lossy = match reduce::classify_payload(&body) {
            reduce::PayloadClass::Stack => {
                Some((crushers::Crusher::Stack, crushers::crush_stack(&body)))
            }
            reduce::PayloadClass::TestReport => {
                Some((crushers::Crusher::Test, crushers::crush_test_output(&body)))
            }
            reduce::PayloadClass::Html => {
                Some((crushers::Crusher::Html, crushers::crush_html(&body)))
            }
            _ => None,
        };
        if let Some((crusher, Some(crushed))) = lossy
            && crushed.len() * 10 < body.len() * 7
        {
            if let Some(handle) = store(&body) {
                records.push(LaneRecord {
                    lever: JevLever::ECrushers,
                    lane: "e_crushers",
                    decision: "crush_stored",
                    detail: format!(
                        "{} bytes -> {} bytes via {}; full output stored at {handle}",
                        body.len(),
                        crushed.len(),
                        crusher.id()
                    ),
                });
                body = format!(
                    "{}\n{}",
                    crushed.trim_end(),
                    elided_footer(&handle, &body, flags.ask_stored_output)
                );
                store_handle = Some(handle);
            } else {
                records.push(LaneRecord {
                    lever: JevLever::ECrushers,
                    lane: "e_crushers",
                    decision: "keep",
                    detail: format!(
                        "the {} would lose lines, but the store refused the original; keeping today's bytes",
                        crusher.id()
                    ),
                });
            }
        }

        // Base64/data-URI islands and SVG path data go behind typed
        // placeholders, accepted only with the original stored and a saving
        // that pays for the footer. A secret-looking payload is not archived,
        // so it keeps its bytes.
        if store_handle.is_none() && crushers::secret_presence(&body).is_none() {
            let blobs = crushers::crush_embedded_blobs(&body);
            let svg = crushers::crush_svg(blobs.as_deref().unwrap_or(&body));
            if let Some(crushed) = svg.or(blobs)
                && crushed.len() + BLOB_MIN_SAVING_BYTES <= body.len()
            {
                if let Some(handle) = store(&body) {
                    records.push(LaneRecord {
                        lever: JevLever::ECrushers,
                        lane: "e_crushers",
                        decision: "crush_stored",
                        detail: format!(
                            "{} bytes -> {} bytes via embedded_blob_crusher+svg_crusher; full output stored at {handle}",
                            body.len(),
                            crushed.len()
                        ),
                    });
                    body = format!(
                        "{}\n[full output stored at {handle} — read that file for the bytes behind each placeholder]",
                        crushed.trim_end()
                    );
                    store_handle = Some(handle);
                } else {
                    records.push(LaneRecord {
                        lever: JevLever::ECrushers,
                        lane: "e_crushers",
                        decision: "keep",
                        detail: "the blob placeholders would lose bytes, but the store refused the original; keeping today's bytes".to_owned(),
                    });
                }
            }
        }
    }

    // 3. Importance extraction: lossy, stored first, gated on the literals.
    if flags.importance && !is_document && body.len() >= limits.importance_bytes {
        let options = reduce::ExtractOptions::default();
        if let Some(extracted) = reduce::extract_important(&body, &options) {
            if !reduce::preserves_literals(&body, &extracted.text) {
                records.push(LaneRecord {
                    lever: JevLever::EImportance,
                    lane: "e_importance",
                    decision: "keep",
                    detail: format!(
                        "a reduction would have dropped {} literal(s); keeping today's bytes",
                        reduce::lost_literals(&body, &extracted.text).len()
                    ),
                });
            } else if let Some(handle) = store(&body) {
                records.push(LaneRecord {
                    lever: JevLever::EImportance,
                    lane: "e_importance",
                    decision: "extract",
                    detail: format!(
                        "{} bytes -> {} bytes, {} lines elided, stored at {handle}",
                        body.len(),
                        extracted.text.len(),
                        extracted.removed_lines
                    ),
                });
                body = format!(
                    "{}\n{}",
                    extracted.text.trim_end(),
                    elided_footer(&handle, &body, flags.ask_stored_output)
                );
                store_handle = Some(handle);
            } else {
                records.push(LaneRecord {
                    lever: JevLever::EImportance,
                    lane: "e_importance",
                    decision: "keep",
                    detail: "the store refused the original; not losing a byte".to_owned(),
                });
            }
        }
    }

    LaneOutcome {
        body,
        records,
        store_handle,
        is_document,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain command whose output is worth reducing. Nothing about it is
    /// line-addressed or a document, so the fixtures below reach the stages they
    /// were written for; the guards have their own tests.
    const TOOL: &str = "run_terminal_command";
    const COMMAND: &str = "cargo build";
    const LIMITS: LaneLimits = LaneLimits {
        crushers_bytes: 2_000,
        reuse_bytes: 2_000,
        importance_bytes: 2_000,
    };

    fn no_reuse() -> impl FnMut(&str) -> ReuseAnswer {
        |_| ReuseAnswer::First
    }

    fn seen_reuse(_: &str) -> ReuseAnswer {
        ReuseAnswer::Seen("read_file(src/previous.txt)".to_owned())
    }

    fn refusing_store() -> impl Fn(&str) -> Option<String> {
        |_| None
    }

    fn build_log() -> String {
        let mut log = String::new();
        for i in 0..300 {
            log.push_str(&format!(
                "   Compiling crate-{i} v0.1.0 (/Users/x/y/crate-{i})\n       Fresh (0.4s)\n       Fresh (0.4s)\n\n"
            ));
        }
        log.push_str("error[E0308]: mismatched types\n  --> src/client.rs:868:5\n");
        log.push_str("    Finished `dev` profile in 120.5s\n");
        log
    }

    /// A crash report as a runtime prints one: locating frames plus the register
    /// dump nobody reads. The dump lines carry addresses, which are literals, so
    /// this fixture is the one the gate must refuse.
    fn stack_with_addresses() -> String {
        let mut out = String::from("thread 'main' panicked at crates/client/src/lib.rs:412:9:\n");
        out.push_str("caused by: timeout while waiting for the sampler\n");
        for i in 0..40 {
            out.push_str(&format!(
                "             at crates/module_{i}/src/lib.rs:{}:9\n",
                100 + i
            ));
        }
        for i in 0..30 {
            out.push_str(&format!(
                "0x00007f{i:08x}  0x0000000000000000  0x00007ffee{i:05x}\n"
            ));
        }
        out
    }

    /// A crash report whose dump lines carry no addresses: the same shape, and
    /// here the reduction is allowed to fire.
    fn stack_without_addresses() -> String {
        let mut out = String::from("thread 'main' panicked at crates/client/src/lib.rs:412:9:\n");
        out.push_str("caused by: the sampler never answered\n");
        for i in 0..40 {
            out.push_str(&format!(
                "             at crates/module_{i}/src/lib.rs:{}:9\n",
                100 + i
            ));
        }
        for _ in 0..30 {
            out.push_str("register state unavailable on this platform\n");
        }
        out
    }

    /// A test runner's report: failing cases with their assertion text, and the
    /// banner lines a reader never acts on.
    fn test_report() -> String {
        let mut out = String::from(
            "============================= test session starts ==============================\n",
        );
        out.push_str("platform here, runner present\n");
        out.push_str("plugins: anyio, xdist, cov, mock\n");
        out.push_str("collected files, running them now\n");
        for i in 0..60 {
            out.push_str("plugin line with short words only here\n");
            if i % 10 == 0 {
                out.push_str(&format!(
                    "FAILED tests/test_module_{i}.py::case_{i} - AssertionError: assert expected == actual\n"
                ));
            }
        }
        out.push_str("=== FAILURES ===\n");
        out.push_str("short test summary follows\n");
        out
    }

    /// A columnar listing: unique paths, one per row, padded for a human to read.
    fn padded_listing() -> String {
        let mut out = String::new();
        for i in 0..90 {
            out.push_str(&format!(
                "-rw-r--r--  1 root  root   4096 Jan  1 00:00 store/path_{i}/entry\n"
            ));
        }
        out
    }

    /// A recursive listing as a tool actually returns one: a header per
    /// directory, `total 0`, `.` and `..` entries, and the files under it. The
    /// repeated lines are what the crushers are allowed to collapse; the unique
    /// paths are what they must keep.
    fn listing() -> String {
        let mut out = String::new();
        for dir in 0..60 {
            out.push_str(&format!("./crates/module_{dir}:\n"));
            out.push_str("total 0\n");
            out.push_str("drwxr-xr-x  2 samuel staff   64 Sep 18 10:22 .\n");
            out.push_str("drwxr-xr-x  8 samuel staff  256 Sep 18 10:22 ..\n");
            for file in 0..4 {
                out.push_str(&format!(
                    "-rw-r--r--  1 samuel staff  4096 Sep 18 10:22 file_{file}.rs\n"
                ));
            }
        }
        out
    }

    /// A listing of nothing but unique lines is not reducible, and the pipeline
    /// must say so by changing nothing (the app's skip-set, C.1 #26).
    fn unique_listing() -> String {
        (0..300)
            .map(|i| format!("-rw-r--r--  1 samuel staff 4096 Sep 18 10:22 src/module_{i}.rs"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A diff whose context is code (no numbers of its own): dropping the
    /// context is then literal-preserving, which is what the diff crusher is for.
    fn diff() -> String {
        let mut out = String::from(
            "diff --git a/src/x.rs b/src/x.rs\n--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1,40 +1,40 @@\n",
        );
        for _ in 0..200 {
            out.push_str(" use std::collections::BTreeMap;\n");
            out.push_str(" /// A doc comment the reader does not need again.\n");
        }
        out.push_str("-let old = 1;\n+let new = 2;\n");
        out
    }

    /// A large prose document as one actually reads: sentences with no numbers
    /// of their own, and a path only where the text points at the code. Those few
    /// lines are what the importance pass keeps; the filler sentences are what it
    /// elides — and the numbers rule is why the filler must not carry any.
    fn prose() -> String {
        let mut doc = String::new();
        for i in 0..120 {
            if i % 12 == 0 {
                doc.push_str(
                    "SECTION. The rule lives in crates/x/src/lib.rs and the tests that pin it sit \
beside it, in the same crate.\n\n\n\n",
                );
                continue;
            }
            doc.push_str(
                "The harness keeps the catalogues and the levers, and the model is only consulted \
when the cheap lane cannot decide, because a closed task with a guard is cheaper and safer \
than an open question. The rest of this paragraph exists to be long enough that a reader \
would rather skip it than read it twice, which is the whole point of the pass.\n\n\n\n",
            );
        }
        doc
    }

    /// The gate the plan cares about most: with every lane off, the pipeline is
    /// the identity — not "close to", byte for byte.
    #[test]
    fn with_every_flag_off_the_payload_is_byte_identical() {
        for fixture in [build_log(), listing(), unique_listing(), diff(), prose()] {
            let mut reuse = no_reuse();
            let outcome = reduce_payload(
                TOOL,
                COMMAND,
                &fixture,
                LaneFlags::off(),
                LIMITS,
                &mut reuse,
                &refusing_store(),
            );
            assert_eq!(outcome.body, fixture, "flags off must change nothing");
            assert!(outcome.records.is_empty(), "and must record nothing");
            assert!(outcome.store_handle.is_none());
            assert_eq!(outcome.saved_fraction(&fixture), 0.0);
        }
    }

    /// The fixture set the plan names, through the shipped pipeline: each one
    /// shrinks, keeps its literals, and the original is retrievable.
    #[test]
    fn the_fixture_set_shrinks_and_every_literal_survives() {
        let dir = tempfile::tempdir().expect("temp dir");
        let dir = dir.path().to_path_buf();
        let store = move |payload: &str| {
            crate::jev_store::store_payload_in(&dir, payload).map(|path| path.display().to_string())
        };
        let flags = LaneFlags {
            crushers: true,
            importance: true,
            read_reuse: true,
            ask_stored_output: false,
        };

        // A payload with nothing to collapse is left alone, on purpose.
        let unique = unique_listing();
        let mut reuse = no_reuse();
        let untouched = reduce_payload(TOOL, COMMAND, &unique, flags, LIMITS, &mut reuse, &store);
        assert_eq!(untouched.body, unique, "a unique listing is not reducible");

        for (name, fixture) in [
            ("build log", build_log()),
            ("listing", listing()),
            ("prose", prose()),
        ] {
            let mut reuse = no_reuse();
            let outcome =
                reduce_payload(TOOL, COMMAND, &fixture, flags, LIMITS, &mut reuse, &store);
            let saved = outcome.saved_fraction(&fixture);
            println!(
                "{name}: {} -> {} bytes ({:.1}% saved)",
                fixture.len(),
                outcome.body.len(),
                saved * 100.0
            );

            assert!(saved > 0.10, "{name} barely shrank: {saved}");
            // The marker counts what went, and the original reads back exactly.
            if let Some(handle) = &outcome.store_handle {
                let stored = std::fs::read_to_string(handle).expect("handle reads");
                assert_eq!(stored, fixture, "{name}: the store must be byte-exact");
                assert!(outcome.body.contains(handle), "{name}: the marker names it");
                assert!(outcome.body.contains("lines elided"));
            }
            // Nothing a reader acts on is gone: paths, `file:line`, numbers and
            // the error vocabulary are all still there.
            let lost = reduce::lost_literals(&fixture, &outcome.body);
            assert!(lost.is_empty(), "{name} lost literals: {lost:#?}");
            assert!(!outcome.records.is_empty(), "{name} recorded nothing");
        }

        // A diff is a document: the payload *is* the answer the reader asked for,
        // so both rewriting stages stay out of it and the bytes are identical.
        let diff = diff();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &diff, flags, LIMITS, &mut reuse, &store);
        assert!(outcome.is_document, "a unified diff is a document");
        assert_eq!(
            outcome.body, diff,
            "and a document is never rewritten, whatever its class"
        );
    }

    /// A reduction that would drop a literal is refused, and the payload is kept
    /// whole even though the store was available: this is the gate, not a hope.
    #[test]
    fn a_reduction_that_would_lose_a_literal_is_refused() {
        // A payload whose literals live in the middle, where the extraction
        // elides: the gate must notice and keep the bytes.
        let mut payload = String::new();
        for i in 0..400 {
            payload.push_str(&format!("filler line {i} with no structure at all\n"));
        }
        payload.push_str("error: /tmp/important/path.rs:12 could not be found at 42ms\n");
        for i in 0..400 {
            payload.push_str(&format!("more filler {i}\n"));
        }
        let dir = tempfile::tempdir().expect("temp dir");
        let dir = dir.path().to_path_buf();
        let store = move |payload: &str| {
            crate::jev_store::store_payload_in(&dir, payload).map(|path| path.display().to_string())
        };
        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            TOOL,
            COMMAND,
            &payload,
            LaneFlags {
                crushers: false,
                importance: true,
                read_reuse: false,
                ask_stored_output: false,
            },
            LIMITS,
            &mut reuse,
            &store,
        );
        // The filler lines carry numbers (`filler line 0` … `filler line 399`)
        // and the elided middle would take most of them: the gate refuses, the
        // body is untouched, and the record says why.
        assert_eq!(outcome.body, payload, "a refused reduction changes nothing");
        assert!(outcome.store_handle.is_none(), "and stores nothing");
        assert_eq!(outcome.records.len(), 1);
        assert_eq!(outcome.records[0].decision, "keep");
        assert!(
            outcome.records[0].detail.contains("literal"),
            "the record names the reason: {}",
            outcome.records[0].detail
        );

        // The same payload with its numbers given no literal weight (nothing in
        // the middle to lose) does reduce, and the store carries the original.
        let mut reversible = String::new();
        for _ in 0..400 {
            reversible.push_str("filler line with no structure at all\n");
        }
        reversible.push_str("error: src/main.rs:12 could not be found\n");
        for _ in 0..400 {
            reversible.push_str("more filler with no digits\n");
        }
        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            TOOL,
            COMMAND,
            &reversible,
            LaneFlags {
                crushers: false,
                importance: true,
                read_reuse: false,
                ask_stored_output: false,
            },
            LIMITS,
            &mut reuse,
            &store,
        );
        assert!(outcome.body.len() < reversible.len(), "this one reduces");
        assert!(outcome.body.contains("error: src/main.rs:12"));
        let handle = outcome.store_handle.expect("the store kept it");
        assert_eq!(
            std::fs::read_to_string(&handle).expect("reads"),
            reversible,
            "byte-exact recovery"
        );
    }

    /// Every newly reachable class, driven through the shipped pipeline: the
    /// transform the class table names is the one that fires, and nothing a
    /// reader acts on is lost.
    #[test]
    fn each_new_class_fires_the_transform_the_table_names() {
        let flags = LaneFlags {
            crushers: true,
            importance: false,
            read_reuse: false,
            ask_stored_output: false,
        };
        let store = refusing_store();

        // The columnar pass is the clearest new win: the rows are unique, so the
        // repeat collapse has nothing to do and the padding is the whole gain.
        let listing = padded_listing();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &listing, flags, LIMITS, &mut reuse, &store);
        assert!(
            outcome.body.len() < listing.len(),
            "a padded listing must shrink"
        );
        let detail = &outcome.records[0].detail;
        assert!(
            detail.contains("padded_table_compact"),
            "the columnar pass is what fires: {detail}"
        );
        assert!(
            !outcome.body.contains("   "),
            "alignment runs collapse to a tab"
        );
        assert!(
            reduce::lost_literals(&listing, &outcome.body).is_empty(),
            "every path survives the collapse"
        );

        // A test report: the banner lines go, the failures and their assertion
        // text stay.
        let report = test_report();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &report, flags, LIMITS, &mut reuse, &store);
        let detail = outcome
            .records
            .first()
            .map(|record| record.detail.clone())
            .unwrap_or_default();
        assert!(
            detail.contains("test_crusher"),
            "the test pass fires; records were {:?}",
            outcome.records
        );
        assert!(
            outcome
                .body
                .contains("AssertionError: assert expected == actual"),
            "the assertion text is the thing a reader acts on"
        );
        assert!(
            reduce::lost_literals(&report, &outcome.body).is_empty(),
            "and no literal goes with it"
        );

        // A crash report with no addresses in its dump: the stack pass fires.
        let stack = stack_without_addresses();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &stack, flags, LIMITS, &mut reuse, &store);
        let detail = &outcome.records[0].detail;
        assert!(
            detail.contains("stack_crusher"),
            "the stack pass fires: {detail}"
        );
        assert!(
            outcome
                .body
                .contains("panicked at crates/client/src/lib.rs:412:9"),
            "the line that says where it broke stays"
        );
        assert!(
            reduce::lost_literals(&stack, &outcome.body).is_empty(),
            "no literal goes with the dumps"
        );
    }

    /// A register dump carries addresses, so the literal gate refuses the stack
    /// crusher; with the original stored the reduction is accepted instead, and
    /// a diff never reaches that path.
    #[test]
    fn a_lossy_class_crusher_is_accepted_only_with_the_original_stored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let dir = dir.path().to_path_buf();
        let store = move |payload: &str| {
            crate::jev_store::store_payload_in(&dir, payload).map(|path| path.display().to_string())
        };
        let flags = LaneFlags {
            crushers: true,
            importance: false,
            read_reuse: false,
            ask_stored_output: false,
        };

        let stack = stack_with_addresses();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &stack, flags, LIMITS, &mut reuse, &store);
        let handle = outcome
            .store_handle
            .as_deref()
            .expect("the original is stored");
        assert!(
            outcome.body.len() < stack.len() * 7 / 10,
            "the dump is elided"
        );
        assert!(
            outcome
                .body
                .contains(&format!("[full output stored at {handle}"))
        );
        assert_eq!(
            outcome.records.last().map(|r| r.decision),
            Some("crush_stored")
        );
        assert_eq!(
            std::fs::read_to_string(handle).expect("handle reads"),
            stack
        );

        let diff = diff();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &diff, flags, LIMITS, &mut reuse, &store);
        assert_eq!(outcome.body, diff, "a diff is untouched");
        assert!(outcome.store_handle.is_none());
    }

    /// A data URI or base64 island is bytes no reader acts on: it goes behind a
    /// typed placeholder only with the original stored, and stays when the
    /// store refuses, the call is exact-output or the payload looks secret.
    #[test]
    fn a_blob_island_becomes_a_placeholder_only_with_the_original_stored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let dir = dir.path().to_path_buf();
        let store = move |payload: &str| {
            crate::jev_store::store_payload_in(&dir, payload).map(|path| path.display().to_string())
        };
        let flags = LaneFlags {
            crushers: true,
            importance: false,
            read_reuse: false,
            ask_stored_output: false,
        };
        let payload = format!(
            "rendered thumbnail for report 42\ndata:image/png;base64,{}\nwrote 1 file in 0.4s\n",
            "iVBORw0KGgo".repeat(400)
        );
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &payload, flags, LIMITS, &mut reuse, &store);
        let handle = outcome
            .store_handle
            .as_deref()
            .expect("the original is stored");
        assert!(outcome.body.contains("<blob sha="), "{}", outcome.body);
        assert!(outcome.body.contains("rendered thumbnail for report 42"));
        assert!(outcome.body.contains("wrote 1 file in 0.4s"));
        assert!(outcome.body.len() + 1_024 < payload.len());
        assert_eq!(
            std::fs::read_to_string(handle).expect("handle reads"),
            payload
        );

        let refused = refusing_store();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &payload, flags, LIMITS, &mut reuse, &refused);
        assert_eq!(outcome.body, payload, "no stored original, no placeholder");

        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            TOOL,
            "cat thumb.txt",
            &payload,
            flags,
            LIMITS,
            &mut reuse,
            &store,
        );
        assert_eq!(
            outcome.body, payload,
            "an exact-output call keeps its bytes"
        );

        let secret = format!(
            "OPENAI_API_KEY=sk-proj-FAKEKEYabcdefghijklmnopqrstuvwxyz0123456789\n{payload}"
        );
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &secret, flags, LIMITS, &mut reuse, &store);
        assert!(
            !outcome.body.contains("<blob sha="),
            "a secret-looking payload is not archived"
        );
    }

    /// The literal gate is what decides the aggressive class transforms, and it
    /// says no when the bytes it would drop carry something a reader may need:
    /// the addresses in a register dump, or a lockfile's versions.
    #[test]
    fn a_class_transform_that_would_lose_a_literal_is_refused_by_the_chain() {
        let flags = LaneFlags {
            crushers: true,
            importance: false,
            read_reuse: false,
            ask_stored_output: false,
        };
        let store = refusing_store();
        let stack = stack_with_addresses();
        let mut reuse = no_reuse();
        let outcome = reduce_payload(TOOL, COMMAND, &stack, flags, LIMITS, &mut reuse, &store);
        assert!(
            !outcome.body.contains("stack_crusher"),
            "the stack pass must not be recorded as applied: {:?}",
            outcome.records
        );
        let lost = reduce::lost_literals(&stack, &outcome.body);
        assert!(
            lost.is_empty(),
            "whatever the chain did, the addresses are still there: {lost:#?}"
        );
    }

    /// The guard the catalogue calls `distill_exact_rg`: a line-addressed payload
    /// is never rewritten, whichever tool produced it.
    #[test]
    fn an_exact_output_call_is_never_rewritten() {
        let flags = LaneFlags {
            crushers: true,
            importance: true,
            read_reuse: true,
            ask_stored_output: false,
        };
        let store = refusing_store();
        for (tool, command) in [
            ("grep", "rg -n timeout src"),
            ("run_terminal_command", "grep -R timeout src"),
            ("run_terminal_command", "sed -n 1,40p src/main.rs"),
            ("run_terminal_command", "git show HEAD"),
            ("run_terminal_command", "awk '{print $1}' out.txt"),
        ] {
            let payload = padded_listing();
            let mut reuse = no_reuse();
            let outcome =
                reduce_payload(tool, command, &payload, flags, LIMITS, &mut reuse, &store);
            assert_eq!(
                outcome.body, payload,
                "{tool} {command} is line-addressed and must pass through byte for byte"
            );
            assert_eq!(outcome.records[0].decision, "keep");
            assert!(
                outcome.records[0].detail.contains("exact-output"),
                "the record names the guard: {}",
                outcome.records[0].detail
            );
        }
    }

    #[test]
    fn exact_output_wins_before_read_reuse() {
        let payload = padded_listing();
        let mut reuse = seen_reuse;
        let outcome = reduce_payload(
            "grep",
            "rg -n timeout src",
            &payload,
            LaneFlags {
                crushers: true,
                importance: true,
                read_reuse: true,
                ask_stored_output: false,
            },
            LIMITS,
            &mut reuse,
            &refusing_store(),
        );
        assert_eq!(outcome.body, payload);
        assert_eq!(outcome.records[0].lane, "e_crushers");
        assert_eq!(outcome.records[0].decision, "keep");
    }

    #[test]
    fn progress_shrinks_but_diagnostics_keep_or_recover_the_raw_output() {
        let job = "downloading registry.example.invalid/packages/a-really-long-package-name-with-build-metadata";
        let mut progress = String::new();
        for percent in 0..100 {
            progress.push_str(&format!("{job} {percent}%\r"));
        }
        progress.push_str(&format!("{job} 100% done\n"));
        let original = progress.clone();
        let dir = tempfile::tempdir().expect("temp dir");
        let dir = dir.path().to_path_buf();
        let store = move |payload: &str| {
            crate::jev_store::store_payload_in(&dir, payload).map(|path| path.display().to_string())
        };
        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            TOOL,
            COMMAND,
            &progress,
            LaneFlags {
                crushers: true,
                importance: false,
                read_reuse: false,
                ask_stored_output: false,
            },
            LIMITS,
            &mut reuse,
            &store,
        );
        assert!(
            outcome.body.len() < original.len(),
            "progress should shrink"
        );
        let handle = outcome.store_handle.as_deref().expect("raw frames stored");
        assert_eq!(std::fs::read_to_string(handle).unwrap(), original);
        assert!(outcome.body.contains(handle));

        let diagnostic = "error: src/main.rs:12 exit code 1\rdownloading 100%\n";
        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            TOOL,
            COMMAND,
            diagnostic,
            LaneFlags {
                crushers: true,
                importance: false,
                read_reuse: false,
                ask_stored_output: false,
            },
            LaneLimits {
                crushers_bytes: 1,
                ..LIMITS
            },
            &mut reuse,
            &refusing_store(),
        );
        assert_eq!(
            outcome.body, diagnostic,
            "diagnostics are never overwritten"
        );
        assert!(outcome.store_handle.is_none());
    }

    /// A document is the answer the model asked for, so the rewriting stages stay
    /// out of it even when the payload would otherwise shrink.
    #[test]
    fn a_document_is_never_rewritten() {
        let flags = LaneFlags {
            crushers: true,
            importance: true,
            read_reuse: true,
            ask_stored_output: false,
        };
        let store = refusing_store();
        let payload = build_log();
        for command in [
            "cat src/main.rs",
            "jq . package.json",
            "git show HEAD:src/lib.rs",
        ] {
            let mut reuse = no_reuse();
            let outcome = reduce_payload(
                "run_terminal_command",
                command,
                &payload,
                flags,
                LIMITS,
                &mut reuse,
                &store,
            );
            assert_eq!(
                outcome.body, payload,
                "{command} dumps a document: the bytes are the answer"
            );
            assert!(outcome.is_document, "{command} is a document producer");
        }
    }

    /// Skill text stays verbatim whichever tool read it, and so does a payload
    /// whose class has no gain.
    #[test]
    fn skill_text_and_a_no_gain_payload_are_never_rewritten() {
        let flags = LaneFlags {
            crushers: true,
            importance: true,
            read_reuse: true,
            ask_stored_output: false,
        };
        let store = refusing_store();
        let payload = padded_listing();

        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            "read_file",
            "/Users/x/.grok/skills/deploy/SKILL.md",
            &payload,
            flags,
            LIMITS,
            &mut reuse,
            &store,
        );
        assert_eq!(outcome.body, payload, "skill bodies stay verbatim");

        // With the crushers off, the same payload that shrank above is untouched.
        let mut reuse = no_reuse();
        let outcome = reduce_payload(
            TOOL,
            COMMAND,
            &payload,
            LaneFlags::off(),
            LIMITS,
            &mut reuse,
            &store,
        );
        assert_eq!(outcome.body, payload, "levers off is today's bytes");
        assert!(outcome.records.is_empty());
    }

    /// A repeated payload becomes a pointer, and only a repeated one.
    #[test]
    fn a_repeated_payload_becomes_a_pointer_to_the_first_copy() {
        let fixture = build_log();
        let mut seen: Option<String> = None;
        let store = refusing_store();
        let flags = LaneFlags {
            crushers: true,
            importance: true,
            read_reuse: true,
            ask_stored_output: false,
        };

        let mut reuse = |hash: &str| match &seen {
            Some(first) if first == hash => ReuseAnswer::Seen("read_file(src/a.rs)".to_owned()),
            _ => {
                seen = Some(hash.to_owned());
                ReuseAnswer::First
            }
        };
        let first = reduce_payload(TOOL, COMMAND, &fixture, flags, LIMITS, &mut reuse, &store);
        assert!(
            first.body.len() < fixture.len(),
            "the first send still shrinks"
        );
        assert!(
            first
                .records
                .iter()
                .all(|record| record.lane != "e_read_reuse"),
            "the first send is not a reuse"
        );

        let second = reduce_payload(TOOL, COMMAND, &fixture, flags, LIMITS, &mut reuse, &store);
        assert!(
            second.body.contains("already sent this session"),
            "the second send is a pointer: {}",
            second.body
        );
        assert!(second.body.len() < 200);
        assert_eq!(second.records[0].lane, "e_read_reuse");
    }

    #[test]
    fn a_complete_bun_success_has_a_truthful_zero_generation_status() {
        // This is the shape emitted by the installed Bun 1.3.13 probe: a
        // successful run omits zero-valued skip/todo summary lines.
        let output = "bun test v1.3.13 (bf2e2cec)\n\nsuccess.test.ts:\n(pass) success\n\n 1 pass\n 0 fail\n 1 expect() calls\nRan 1 test across 1 file. [9.00ms]\n";
        let status = bun_test_status("/opt/homebrew/bin/bun test", output, 0, false, false, None)
            .expect("complete successful Bun summary");
        assert_eq!(status.tests, 1);
        assert_eq!(status.files, 1);
        assert_eq!(status.expectations, Some(1));
        assert_eq!(status.skipped, 0);
        let rendered = status.render("/opt/homebrew/bin/bun test", "/tmp/jev/store/abc.txt");
        assert!(rendered.contains("bun test: PASS"));
        assert!(rendered.contains("tests: 1"));
        assert!(rendered.contains("failed: 0"));
        assert!(rendered.contains("skipped: 0"));
        assert!(rendered.contains("/tmp/jev/store/abc.txt"));
    }

    #[test]
    fn bun_status_refuses_failure_skip_incomplete_and_untrusted_exit_metadata() {
        let failed = "bun test v1.3.0\n1 pass\n1 fail\n0 skip\nRan 2 tests across 1 file.\n";
        assert!(bun_test_status("bun test", failed, 1, false, false, None).is_none());

        let skipped = "bun test v1.3.0\n1 pass\n0 fail\n1 skip\nRan 2 tests across 1 file.\n";
        assert!(bun_test_status("bun test", skipped, 0, false, false, None).is_none());

        let incomplete =
            "bun test v1.3.0\n1 pass\n0 fail\n0 skip\nRan 1 test across 1 file.\nincomplete\n";
        assert!(bun_test_status("bun test", incomplete, 0, false, false, None).is_none());
        assert!(bun_test_status("bun test", skipped, 0, true, false, None).is_none());
        assert!(bun_test_status("bun test", skipped, 0, false, true, None).is_none());
        assert!(bun_test_status("bun test", skipped, 0, false, false, Some("SIGTERM")).is_none());
        assert!(bun_test_status("npm test", skipped, 0, false, false, None).is_none());
        assert!(bun_test_status("echo bun test", skipped, 0, false, false, None).is_none());
        assert!(bun_test_status("bunx test", skipped, 0, false, false, None).is_none());
        assert!(bun_test_status("bun run test", skipped, 0, false, false, None).is_none());
    }

    #[test]
    fn bun_status_rejects_concatenated_summaries_even_with_zero_exit() {
        let concatenated = concat!(
            "bun test v1.3.13\n1 pass\n1 fail\n1 expect() calls\nRan 2 tests across 1 file.\n",
            "bun test v1.3.13\n1 pass\n0 fail\n1 expect() calls\nRan 1 test across 1 file.\n",
        );
        assert!(
            bun_test_status(
                "/opt/homebrew/bin/bun test",
                concatenated,
                0,
                false,
                false,
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn bun_status_rejects_compound_commands_even_with_a_final_all_pass_summary() {
        let passing =
            "bun test v1.3.13\n1 pass\n0 fail\n1 expect() calls\nRan 1 test across 1 file.\n";
        assert!(
            bun_test_status(
                "bun test failing.test.ts; bun test passing.test.ts",
                passing,
                0,
                false,
                false,
                None,
            )
            .is_none()
        );
    }

    #[test]
    fn bounded_tool_evidence_keeps_status_and_failure_lines() {
        let mut output = format!(
            "heading\n{}\nlong progress noise\n{}\n",
            "test src/client.test.ts ... FAILED", "1 failed, 0 passed"
        );
        output.push_str(&"noise\n".repeat(4_000));
        let evidence = bounded_tool_evidence(&output, 256).expect("bounded source evidence");
        assert!(evidence.len() <= 256);
        assert!(evidence.contains("FAILED"));
        assert!(evidence.contains("1 failed, 0 passed"));
        assert!(
            required_tool_evidence(&output)
                .iter()
                .all(|line| evidence.contains(line))
        );

        let partial = "2 passed\n1 skipped\nrun incomplete\n";
        let required = required_tool_evidence(partial);
        assert!(required.iter().any(|line| line.contains("skipped")));
        assert!(required.iter().any(|line| line.contains("incomplete")));
    }

    #[test]
    fn required_evidence_keeps_distinct_late_failure_and_skip_lines() {
        let output =
            "0 failed, 8 passed\nprogress\n1 failed: src/a.test.ts\n1 skipped: src/b.test.ts\n";
        let required = required_tool_evidence(output);
        assert!(required.iter().any(|line| line.contains("0 failed")));
        assert!(required.iter().any(|line| line.contains("1 failed")));
        assert!(required.iter().any(|line| line.contains("1 skipped")));
        let evidence = bounded_tool_evidence(output, 256).expect("all status evidence fits");
        assert!(required.iter().all(|line| evidence.contains(line)));
    }

    /// Required lines are the anti-fabrication guard: every failure, timeout,
    /// exit and summary form stays mandatory, so a selection cannot turn a
    /// failed run into a passing one. Ordinary prose and test code that only
    /// share a common word with a failure are selectable, or results made of
    /// them were deferred as "required-dominates" and never narrowed.
    #[test]
    fn required_evidence_is_diagnostic_lines_not_common_words() {
        let diagnostics = [
            "error[E0308]: mismatched types",
            "src/a.ts(3,4): error TS2322: Type 'x' is not assignable",
            "AssertionError: expected 1 to equal 2",
            "TypeError: cannot read properties of undefined",
            "thread 'main' panicked at src/lib.rs:3:5",
            "E       assert 1 == 2",
            "not ok 3 - parses the header",
            "bash: foo: command not found",
            "ls: missing: No such file or directory",
            "the job timed out after 600s",
            "Process exited with code 1",
            "exit status 2",
            "FAILED tests/test_a.py::test_b - assert 1 == 2",
            "failures:",
            "Traceback (most recent call last):",
            "test result: ok. 3 passed; 0 failed",
            "2 pending",
        ];
        let prose = [
            "I did not run the full suite; the run was out of scope.",
            "    assert_eq!(lane.kind(), expected);",
            "// TODO: skip the cache when it is not warm",
            "Run `cargo fix` to apply the pending suggestions.",
        ];
        let text = diagnostics
            .iter()
            .chain(&prose)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        let required = required_tool_evidence(&text);
        for line in diagnostics {
            assert!(
                required.iter().any(|kept| kept == line),
                "{line} must stay required"
            );
        }
        for line in prose {
            assert!(
                !required.iter().any(|kept| kept == line.trim()),
                "{line} is selectable"
            );
        }
    }

    #[test]
    fn bounded_evidence_selects_late_status_from_a_large_source() {
        let mut output = "noise\n".repeat(9_000);
        output.push_str(
            "0 failed, 40 passed\n1 failed: src/late.test.ts\n1 skipped: src/skip.test.ts\n",
        );
        assert!(output.len() > 32 * 1024);
        let evidence = bounded_tool_evidence(&output, 1_024).expect("bounded source slice");
        assert!(evidence.len() <= 1_024);
        assert!(evidence.contains("1 failed: src/late.test.ts"));
        assert!(evidence.contains("1 skipped: src/skip.test.ts"));
    }

    #[test]
    fn bounded_tool_evidence_defers_when_required_source_line_cannot_fit() {
        let output = format!("error: {}", "x".repeat(100));
        assert!(bounded_tool_evidence(&output, 32).is_none());
    }

    /// A model without `ask_stored_output` would call a tool it does not have
    /// if an elision footer named it: the footer names the tool only when the
    /// model has it and the stored original is one the tool accepts.
    #[test]
    fn an_elision_footer_names_ask_stored_output_only_when_the_model_has_it() {
        let original = "stack frame line\n".repeat(50);
        let handle = crate::jev_store::store_payload(&original)
            .expect("store the original")
            .display()
            .to_string();
        let asked = elided_footer(&handle, &original, true);
        assert!(
            asked.contains("ask_stored_output with that path"),
            "{asked}"
        );
        for footer in [
            elided_footer(&handle, &original, false),
            elided_footer("/tmp/not-a-stored-original.txt", &original, true),
        ] {
            assert!(!footer.contains("ask_stored_output"), "{footer}");
            assert!(
                footer.contains("read that file for the elided lines"),
                "{footer}"
            );
        }
        assert!(asked.contains(&handle));
    }
}
