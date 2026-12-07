// Modified for Distill by Samuel Fajreldines, 2026.
//! The morning report page (upstream `lib/gallery.mjs`).

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;

use crate::runlog::in_progress::{InProgress, ProgressRun};
use crate::runlog::runfile::modern;
use crate::words::{plural, say_what, verdict_say, when};

use super::look_first::{REASON_KINDS, badge_words, decision, trust_line, worst_reason};
use super::run_dir::run_dir;
use super::score::RANKED_BY;
use super::why_not::{ON_CARD, SHORT, reason_parts, reasons_for, shared_state, shown_reasons};

pub fn esc(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// A path or a command may break after its separators, so a narrow column cuts it
/// there before it cuts a word in two.
pub fn breakable(text: &str) -> String {
    let escaped = esc(text);
    let chars: Vec<char> = escaped.chars().collect();
    let mut out = String::with_capacity(escaped.len());
    for (index, c) in chars.iter().enumerate() {
        out.push(*c);
        let breaks = matches!(c, '/' | '\\' | '_' | '.' | '-');
        if breaks
            && chars
                .get(index + 1)
                .is_some_and(|next| !next.is_whitespace())
        {
            out.push_str("<wbr>");
        }
    }
    out
}

/// A folder as one word in a pasted shell command.
pub fn shell_word(folder: &str) -> String {
    static POSIX: OnceLock<Regex> = OnceLock::new();
    static WINDOWS: OnceLock<Regex> = OnceLock::new();
    let safe = if cfg!(windows) {
        WINDOWS.get_or_init(|| Regex::new(r"^[\p{L}\p{N}_@%+=:~./\\-]+$").expect("safe word"))
    } else {
        POSIX.get_or_init(|| Regex::new(r"^[\p{L}\p{N}_@%+=:,~./-]+$").expect("safe word"))
    };
    if !folder.starts_with('~') && safe.is_match(folder) {
        return folder.to_owned();
    }
    if cfg!(windows) {
        format!("\"{folder}\"")
    } else {
        format!("'{}'", folder.replace('\'', "'\\''"))
    }
}

fn is_local_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// The served page starts a run only when it can tell the run is up, and that needs a
/// server on this machine to wait for.
pub fn startable_address(address: &str) -> bool {
    let Some((scheme, rest)) = address.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (authority, None),
    };
    // `new URL` throws on a port over 65535, so the address is not usable.
    if port.is_some_and(|port| port.parse::<u16>().is_err()) {
        return false;
    }
    // `new URL` lowercases the host, and the page tests the lowercased name.
    is_local_host(&host.to_ascii_lowercase())
}

/// Node's `pathToFileURL(path).href` for the paths a run folder holds. The bytes it
/// leaves alone are the ones Node leaves alone: `@ ( ) + ,` and the rest stay, and
/// `~` is encoded.
pub(crate) fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    let text = text.replace('\\', "/");
    let mut out = String::from("file://");
    // Node's `pathToFileURL` makes `file:///C:/...` of a Windows drive path.
    #[cfg(windows)]
    if !text.starts_with('/') {
        out.push('/');
    }
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'!' | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'-'
                    | b'.'
                    | b'/'
                    | b':'
                    | b';'
                    | b'='
                    | b'@'
                    | b'_'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

const LABEL: [(&str, &str); 5] = [
    ("ship", "Ready to ship"),
    ("fine", "Fine"),
    ("dud", "Needs work"),
    ("look", "Look first"),
    ("mockup", "Mockup"),
];

fn label(key: &str) -> &'static str {
    LABEL
        .iter()
        .find(|(word, _)| *word == key)
        .map(|(_, text)| *text)
        .unwrap_or("")
}

fn group(entry: &Value) -> String {
    if entry.get("mode").and_then(Value::as_str) == Some("mockup") {
        "mockup".to_owned()
    } else {
        decision(entry).unwrap_or_default()
    }
}

/// The one word a run is filed under for the filter buttons.
fn filing(entry: &Value) -> String {
    let group = group(entry);
    if group == "look" {
        worst_reason(
            entry,
            entry.get("matrix"),
            &crate::project::must_not_break::must_not_break_list(Some(entry)),
        )
        .unwrap_or_default()
        .to_owned()
    } else {
        group
    }
}

fn filing_words(key: &str) -> String {
    badge_words(key)
        .map(str::to_owned)
        .unwrap_or_else(|| label(key).to_owned())
}

fn hero_rel(entry: &Value) -> String {
    entry
        .get("heroRel")
        .and_then(Value::as_str)
        .unwrap_or("")
        .strip_prefix(".100x/")
        .unwrap_or_else(|| entry.get("heroRel").and_then(Value::as_str).unwrap_or(""))
        .to_owned()
}

fn rel_url(entry: &Value, mode: &str, dir: &Path, name: &str) -> String {
    if mode == "serve" {
        format!(
            "file/{}/{}",
            entry.get("id").and_then(Value::as_str).unwrap_or(""),
            name
        )
    } else {
        file_url(&dir.join(name))
    }
}

struct Links {
    hero: String,
    report: Option<(String, &'static str, Option<String>)>,
    sheet: Option<String>,
}

fn links(entry: &Value, mode: &str, dir: &Path) -> Links {
    let has = |name: &str| dir.join(name).exists();
    let rel = |name: &str| rel_url(entry, mode, dir, name);
    let matrix_label = entry
        .get("matrix")
        .filter(|matrix| !matrix.is_null())
        .and_then(|matrix| matrix.get("label"))
        .and_then(Value::as_str);
    let sheet = matrix_label.map(|label| format!("shots/{label}/contact-sheet.html"));
    let report = if has("REPORT.html") {
        let href = rel("REPORT.html");
        Some((href.clone(), "Report", Some(format!("{href}#features"))))
    } else if has("REPORT.md") {
        Some((rel("REPORT.md"), "Report as text", None))
    } else {
        None
    };
    Links {
        hero: rel(&hero_rel(entry)),
        report,
        sheet: sheet.filter(|sheet| has(sheet)).map(|sheet| rel(&sheet)),
    }
}

/// A phone screenshot is shown at the width of the card, cropped to its top.
fn is_portrait(file: &Path) -> bool {
    use std::io::Read;
    let Ok(mut handle) = fs::File::open(file) else {
        return false;
    };
    let mut bytes = [0u8; 24];
    if handle.read_exact(&mut bytes).is_err() || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    height as f64 > width as f64 * 1.15
}

fn card(entry: &Value, index: usize, mode: &str) -> String {
    let entry = modern(entry);
    let dir = run_dir(&entry);
    let url = links(&entry, mode, &dir);
    let trust = trust_line(&entry);
    let all = reasons_for(&entry);
    let shown = shown_reasons(&all, ON_CARD);
    let together = shared_state(&all);
    let reason = |item: &super::why_not::Reason| {
        let (title, after) = reason_parts(item, Some(SHORT));
        format!(
            "<li>{}{}</li>",
            esc(&title),
            if !after.is_empty() && together.is_empty() {
                format!(
                    "<span class=\"state {}\">{}</span>",
                    esc(&item.state),
                    esc(&after)
                )
            } else {
                String::new()
            }
        )
    };
    let command = format!(
        "cd {} && {}",
        shell_word(entry.get("path").and_then(Value::as_str).unwrap_or("")),
        entry.get("runCmd").and_then(Value::as_str).unwrap_or("")
    );
    let runs = mode == "serve"
        && entry
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(startable_address);
    let kind = group(&entry);
    let primary = if kind == "look" || kind == "mockup" {
        ""
    } else {
        " class=\"primary\""
    };
    let id = esc(entry.get("id").and_then(Value::as_str).unwrap_or(""));
    let actions = if runs {
        format!(
            "<button type=\"button\"{primary} data-run=\"{id}\">Run and open</button><button type=\"button\" data-stop=\"{id}\" hidden>Stop</button><a class=\"open\" data-open=\"{id}\" target=\"_blank\" rel=\"noopener\" hidden>Open</a>"
        )
    } else {
        format!(
            "<button type=\"button\"{primary} data-copy=\"{}\">Copy run command</button>",
            esc(&command)
        )
    };
    let url_text = entry
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty());
    let mut notes: Vec<&'static str> = Vec::new();
    if mode == "serve" && url_text.is_none() {
        notes.push("No address is on record for it. Copy the command and run it in a terminal.");
    }
    if mode == "serve" && url_text.is_some() && !runs {
        notes.push("Its address is not a server on this machine. Copy the command and run it in a terminal.");
    }
    if url.report.is_none() {
        notes.push("The report of this run is gone from its folder.");
    }
    let hero_file = dir.join(hero_rel(&entry));
    let picture = if hero_file.exists() {
        let portrait = is_portrait(&hero_file);
        format!(
            "<a class=\"shot{}\" href=\"{}\"><img src=\"{}\" alt=\"{}\" loading=\"lazy\">{}</a>",
            if portrait { " tall" } else { "" },
            esc(&url.hero),
            esc(&url.hero),
            esc(&format!(
                "Screenshot of {}",
                entry.get("title").and_then(Value::as_str).unwrap_or("")
            )),
            if portrait {
                "<span class=\"full\">See it full size</span>"
            } else {
                ""
            }
        )
    } else {
        "<div class=\"shot none\">The picture of this run is gone from its folder</div>".to_owned()
    };
    let features = entry.get("features").and_then(Value::as_array);
    let cut = features
        .filter(|features| !features.is_empty())
        .map(|features| {
            let text = format!("{} you can cut", plural(features.len(), "feature"));
            match &url.report {
                Some((_, _, Some(features_href))) => {
                    format!("<a href=\"{}\">{text}</a>", esc(features_href))
                }
                _ => text,
            }
        })
        .unwrap_or_default();
    let mut facts: Vec<String> = Vec::new();
    facts.push(format!(
        "Finished {}",
        esc(&when(
            entry
                .get("finishedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
        ))
    ));
    facts.push(format!(
        "Folder <code>{}</code>",
        esc(&entry
            .get("path")
            .and_then(Value::as_str)
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default())
    ));
    if !cut.is_empty() {
        facts.push(cut);
    }
    if let Some(preview) = entry
        .pointer("/ship/preview")
        .and_then(Value::as_str)
        .filter(|preview| !preview.is_empty())
    {
        facts.push(format!("<a href=\"{}\">Preview online</a>", esc(preview)));
    }
    let facts = facts
        .into_iter()
        .map(|fact| format!("<span>{fact}</span>"))
        .collect::<String>();
    let badge = if kind == "look" {
        (
            format!("look {}", trust.tone),
            badge_words(
                worst_reason(
                    &entry,
                    entry.get("matrix"),
                    &crate::project::must_not_break::must_not_break_list(Some(&entry)),
                )
                .unwrap_or_default(),
            )
            .unwrap_or_default()
            .to_owned(),
        )
    } else {
        (kind.clone(), label(&kind).to_owned())
    };
    let builder_said = if kind == "look" || kind == "mockup" {
        format!(
            "<span>builder said {}</span>",
            esc(&verdict_say(
                entry.get("verdict").and_then(Value::as_str).unwrap_or("")
            ))
        )
    } else {
        String::new()
    };
    let first_reasons = shown.first.iter().map(reason).collect::<Vec<_>>().join("");
    let rest_reasons = shown.rest.iter().map(reason).collect::<Vec<_>>().join("");
    let reasons_html = if all.is_empty() {
        String::new()
    } else {
        format!(
            "<ul class=\"reasons\" aria-label=\"Why not ready to ship\">{first_reasons}</ul>{}",
            if shown.rest.is_empty() {
                String::new()
            } else {
                format!(
                    "<details class=\"more\"><summary>and {} more</summary><ul class=\"reasons\" aria-label=\"More reasons\">{rest_reasons}</ul></details>",
                    shown.rest.len()
                )
            }
        ) + &if together.is_empty() {
            String::new()
        } else {
            format!(
                "<p class=\"state {}\">{}</p>",
                esc(&all[0].state),
                esc(&together)
            )
        }
    };
    let report_link = url
        .report
        .as_ref()
        .map(|(href, label, _)| format!("<a href=\"{}\">{label}</a>", esc(href)))
        .unwrap_or_default();
    let sheet_link = url
        .sheet
        .as_ref()
        .map(|sheet| format!("<a href=\"{}\">Contact sheet</a>", esc(sheet)))
        .unwrap_or_default();
    let notes_html = notes
        .iter()
        .map(|note| format!("<p class=\"note\">{}</p>", esc(note)))
        .collect::<String>();
    let problem = if runs {
        "<p class=\"note problem\" data-problem role=\"status\" hidden></p>"
    } else {
        ""
    };
    let command_html = esc(&command);
    format!(
        "<article class=\"card\" data-verdict=\"{}\" data-id=\"{id}\">
  <div class=\"pic\">{picture}<span class=\"badge {}\">{}</span></div>
  <div class=\"body\">
    <div class=\"head\"><p class=\"rank\"><span>No. {:02}</span>{builder_said}</p><h2>{}</h2></div>
    <p class=\"what\">{}</p>
    <div class=\"trust {}\"><p>{}</p>{reasons_html}</div>
    <p class=\"momentline\"><span>The moment</span>{}</p>
    <div class=\"actions\">{actions}{report_link}{sheet_link}</div>
    {notes_html}{problem}
    <details class=\"cmd\"><summary>The command</summary><code data-command>{command_html}</code></details>
    <p class=\"meta facts\">{facts}</p>
  </div>
</article>",
        esc(&filing(&entry)),
        badge.0,
        esc(&badge.1),
        index + 1,
        esc(entry.get("title").and_then(Value::as_str).unwrap_or("")),
        esc(&say_what(entry.get("pitch").and_then(Value::as_str).unwrap_or(""))),
        trust.tone,
        esc(&trust.text),
        esc(entry.get("moment").and_then(Value::as_str).unwrap_or(""))
    )
}

/// The colors and the corner radius, shared with the report page so the two never drift.
pub const THEME: &str = r##":root{color-scheme:light dark;--bg:#f4f1ea;--panel:#fffdf8;--ink:#1b1a17;--muted:#645f55;--line:#ddd7c9;--ship:#0f6b41;--ship-bg:#d9f0e2;--fine:#7a5200;--fine-bg:#fbebc5;--dud:#a3281f;--dud-bg:#f9d9d5;--pick:#1b1a17;--on-pick:#fffdf8;--r:0}
@media (prefers-color-scheme:dark){:root{--bg:#0b0e14;--panel:#131923;--ink:#eef1f6;--muted:#a3acbb;--line:#262e3d;--ship:#7ce0a8;--ship-bg:#12301f;--fine:#ffb000;--fine-bg:#2a2008;--dud:#ff9d94;--dud-bg:#4a1b18;--pick:#eef1f6;--on-pick:#0b0e14}}
[hidden]{display:none!important}"##;

const STYLE_TAIL: &str = r##"
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);font:16px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif}
main{max-width:1320px;margin:0 auto;padding:40px 24px 80px}
@media (min-width:1800px){main{max-width:min(2400px,100%)}}
header{margin-bottom:20px}
h1{font:700 clamp(2rem,5vw,3rem)/1.05 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;letter-spacing:-.02em;margin:0}
.lede{margin:8px 0 0;color:var(--muted);max-width:60ch}
.lede+.lede{margin-top:2px}
footer{margin-top:32px;display:flex;flex-direction:column;gap:4px;max-width:60ch}
.how{color:var(--muted);font-size:.875rem}
.ranked{border:0;padding:0;color:var(--muted)}
.ranked summary{padding:12px 0;font-size:.875rem}
.ranked p+p{margin-top:8px}
.filters{display:flex;gap:8px;overflow-x:auto;padding:6px;margin:-6px;scrollbar-width:none}
.filters::-webkit-scrollbar{display:none}
.filters button{flex:0 0 auto}
.filters[data-more]{-webkit-mask-image:linear-gradient(to right,#000 calc(100% - 44px),transparent);mask-image:linear-gradient(to right,#000 calc(100% - 44px),transparent)}
.bar{position:sticky;top:0;z-index:5;padding:8px 0;margin-bottom:20px;background:var(--bg);border-bottom:1px solid var(--line)}
.shown{position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap}
button,.actions a{font:inherit;min-height:44px;padding:0 16px;border-radius:0;border:1px solid var(--line);background:var(--panel);color:var(--ink);cursor:pointer;display:inline-flex;align-items:center;text-decoration:none}
button,.actions a{transition:background-color .15s ease-out,border-color .15s ease-out,opacity .15s ease-out}
button:hover:not(:disabled),.actions a:hover{border-color:var(--ink)}
button[aria-pressed="true"],button.primary{background:var(--pick);color:var(--on-pick);border-color:var(--pick)}
button[aria-pressed="true"]:hover,button.primary:hover:not(:disabled){opacity:.85}
button:active:not(:disabled),.actions a:active{transform:translateY(1px)}
button:disabled{opacity:.6;cursor:progress}
button:focus-visible,a:focus-visible,summary:focus-visible{outline:3px solid var(--ink);outline-offset:2px}
summary,.facts a{transition:color .15s ease-out}
summary:hover,.facts a:hover{color:var(--ink)}
.shot img{transition:opacity .15s ease-out}
.shot:hover img{opacity:.9}
.grid{display:grid;gap:24px;grid-template-columns:repeat(auto-fill,minmax(min(100%,20rem),1fr))}
.card{background:var(--panel);border:1px solid var(--line);border-radius:0;overflow:hidden;display:flex;flex-direction:column}
.card[hidden]{display:none}
.shot{display:block;aspect-ratio:4/3;background:var(--line);overflow:hidden;border-radius:0}
.shot img{width:100%;height:100%;object-fit:cover;object-position:top center;display:block}
.shot:focus-visible{outline-offset:-6px}
.shot:not(.tall):focus-visible img{outline:3px solid var(--bg);outline-offset:-3px}
.shot.tall{aspect-ratio:auto;position:relative}
.shot.tall img{width:100%;height:auto;max-height:26rem;object-fit:cover;object-position:top center}
.full{position:absolute;right:10px;bottom:10px;padding:4px 10px;border-radius:0;background:var(--pick);color:var(--on-pick);font-size:.875rem;font-weight:700;pointer-events:none}
.shot.none{display:grid;place-items:center;aspect-ratio:auto;padding:20px 24px 34px;text-align:center;background:var(--bg);border-bottom:1px dashed var(--line);color:var(--muted);font-size:.875rem}
@media (max-width:600px){main{padding-top:24px}header{margin-bottom:12px}h1{font-size:2rem}.shot{aspect-ratio:2/1}.shot.tall{aspect-ratio:auto}.shot.tall img{max-height:26vh}.filters button{padding:0 14px}}
@media (max-width:400px){main{padding-top:16px}header{margin-bottom:12px}h1{font-size:1.75rem}.lede{font-size:.875rem;line-height:1.4}}
@media (max-width:340px){main{padding-inline:16px}.filters{gap:6px}.filters button{padding:0 10px;font-size:.9375rem}}
@media (max-width:600px) and (max-height:700px){.bar{margin-bottom:12px}.shot.tall img{max-height:20vh}}
@media (max-height:520px){.shot{aspect-ratio:auto;height:26vh}.shot.tall img{max-height:26vh}}
.rank{font:700 .875rem/1.3 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.06em;color:var(--muted);margin-bottom:6px;display:flex;flex-wrap:wrap;gap:0 .9em}
.rank span{white-space:nowrap}
.body{padding:24px 20px 20px;display:flex;flex-direction:column;gap:12px;min-width:0;overflow-wrap:anywhere}
.body p{max-width:70ch}
h2{font:700 1.5rem/1.15 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;letter-spacing:-.01em;margin:0}
.badge{font-weight:700;font-size:.875rem;letter-spacing:.04em;text-transform:uppercase;padding:4px 10px;border-radius:0;white-space:nowrap}
.badge.ship{background:var(--ship-bg);color:var(--ship)}.badge.fine,.badge.look.warn{background:var(--fine-bg);color:var(--fine)}.badge.dud,.badge.look{background:var(--dud-bg);color:var(--dud)}.badge.mockup{background:var(--line);color:var(--ink)}
.pic{position:relative}
.pic .badge{position:absolute;left:12px;bottom:-14px;z-index:1;pointer-events:none}
p{margin:0}
.trust{padding:8px 12px;border-radius:0;font-size:1rem}
.trust.bad{background:var(--dud-bg)}
.trust.warn{background:var(--fine-bg)}
.trust.ok{padding:0;color:var(--muted)}
.trust p+p,.reasons+.state,.more+.state{margin-top:6px}
.reasons{margin:4px 0 0;padding-left:1.1rem}
.reasons li+li{margin-top:4px}
.trust .more{border:0;padding:0;margin-top:2px;font-size:.875rem;color:var(--muted)}
.trust .more summary{padding:12px 0}
.trust .more .reasons{margin-top:0;color:var(--ink);font-size:1rem}
.state{display:block;font-size:.875rem;color:var(--muted)}
.state.left{color:var(--dud);font-weight:700}
.momentline span{display:block;font-size:.875rem;letter-spacing:.06em;text-transform:uppercase;color:var(--muted)}
.momentline{font-size:1.125rem}
code{font:.875rem/1.4 ui-monospace,SFMono-Regular,Menlo,monospace}
.cmd code{display:block;margin-top:4px;color:var(--muted);overflow-wrap:anywhere;user-select:all}
.actions{display:flex;flex-wrap:wrap;gap:8px}
.note{color:var(--muted);font-size:.875rem}
.note.problem{color:var(--dud);font-weight:700}
.note.problem a{display:inline-flex;align-items:center;min-height:44px}
details{border-top:1px solid var(--line);padding-top:8px}
summary{cursor:pointer;padding:10px 0}
.meta{color:var(--muted);font-size:.875rem}
.facts{display:flex;flex-wrap:wrap;align-items:center;gap:2px 16px}
.facts a{display:inline-flex;align-items:center;min-height:44px}
.empty{padding:32px 24px;border:1px dashed var(--line);border-radius:0;color:var(--muted);display:flex;flex-direction:column;gap:8px}
.empty b{color:var(--ink)}
.progress{margin-top:32px;display:flex;flex-direction:column;gap:12px;max-width:60ch}
.progress ul{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:12px}
.progress li{padding:16px;border:1px solid var(--line);border-radius:0;background:var(--panel);display:flex;flex-direction:column;gap:4px;overflow-wrap:anywhere}
.progress li.idle{border-style:dashed}
.progress p{margin:0}
.progress .quiet{color:var(--muted);font-size:.875rem}
a{color:inherit}
@media (max-height:520px){main{padding:12px 24px 48px}header{margin-bottom:8px;display:flex;flex-wrap:wrap;align-items:baseline;gap:0 16px}h1{font-size:1.75rem}.lede{margin:0}.bar{margin-bottom:8px}}
/* A phone too short to hold both: the verdict and its first reason come before the sentence that says what the run is, and the line of counts, which the buttons repeat, waits for a screen reader. */
@media (max-width:600px) and (max-height:700px),(max-height:520px) and (min-width:640px){.body>*{order:3}.body>.head{order:0}.body>.trust{order:1}.body>.what{order:2}}
@media (max-width:340px){.rank{font-size:.75rem;letter-spacing:.02em;gap:0 .5em}}
@media (max-width:600px) and (max-height:700px){.lede:not(.left-out){position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0);margin:0}}
@media (max-height:520px) and (min-width:640px){.grid{grid-template-columns:1fr;gap:16px}.card{flex-direction:row}.pic{flex:0 0 34%;display:flex}.pic .shot{flex:1;height:auto;min-width:0;border-radius:0}.pic .shot.tall{align-items:flex-start;padding:12px 0}.pic .shot.tall img{max-height:60vh}.pic .badge{left:auto;right:-14px;top:12px;bottom:auto}.body{flex:1 1 0;padding:14px 24px 14px 28px;gap:8px}}
@media (prefers-reduced-motion:reduce){button,.actions a,summary,.facts a,.shot img{transition:none}button:active:not(:disabled),.actions a:active{transform:none}}
"##;

/// The whole stylesheet: the theme the report page shares, then the page's own rules.
pub fn style() -> String {
    format!("{THEME}{STYLE_TAIL}")
}

/// The copy button. A page opened from a file may not write to the clipboard, so the
/// command is selected and copied the old way, and the button says what happened.
pub const COPY_SCRIPT: &str = r##"
const live=document.body.appendChild(document.createElement('p'));live.setAttribute('role','status');live.style.cssText='position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap';
for(const b of document.querySelectorAll('[data-copy]')){b.addEventListener('click',async()=>{
 const said=b.textContent;const say=(text,ms)=>{b.textContent=text;live.textContent=text;setTimeout(()=>{b.textContent=said;live.textContent='';},ms);};
 try{await navigator.clipboard.writeText(b.dataset.copy);say('Copied',2000);return;}catch{}
 const holder=(b.closest('article,section')||document).querySelector('[data-command]');
 if(!holder){say('Could not copy',2500);return;}
 const fold=holder.closest('details');const wasShut=fold&&!fold.open;if(fold)fold.open=true;
 const range=document.createRange();range.selectNodeContents(holder);const selection=getSelection();selection.removeAllRanges();selection.addRange(range);
 let copied=false;try{copied=document.execCommand('copy');}catch{}
 if(copied){selection.removeAllRanges();if(wasShut)fold.open=false;}
 say(copied?'Copied':'Selected. Press '+(/Mac|iPhone|iPad/.test(navigator.platform)?'Cmd':'Ctrl')+'+C',copied?2000:4000);
});}
"##;

const SCRIPT_HEAD: &str = r##"
const cards=[...document.querySelectorAll('.card')];
const shown=document.querySelector('.shown');
const row=document.querySelector('.filters');
if(row){const more=()=>row.toggleAttribute('data-more',row.scrollLeft+row.clientWidth<row.scrollWidth-1);more();row.addEventListener('scroll',more,{passive:true});addEventListener('resize',more);}
for(const b of document.querySelectorAll('.filters [data-filter]')){b.addEventListener('click',()=>{const f=b.dataset.filter;for(const o of document.querySelectorAll('.filters [data-filter]'))o.setAttribute('aria-pressed',String(o===b));for(const c of cards)c.hidden=f!=='all'&&c.dataset.verdict!==f;if(shown)shown.textContent=f==='all'?'':'Showing '+cards.filter((c)=>!c.hidden).length+' of '+cards.length;});}
"##;

const SCRIPT_TAIL: &str = r##"
const serve=document.body.dataset.mode==='serve';
if(serve){
 const post=(p)=>fetch(p,{method:'POST',headers:{'X-100x':'1'}}).then(r=>r.json());
 const paint=(s)=>{for(const c of cards){const st=s[c.dataset.id]||{};const run=c.querySelector('[data-run]'),stop=c.querySelector('[data-stop]'),open=c.querySelector('[data-open]');if(!run)continue;run.hidden=!!st.running;stop.hidden=!st.running;open.hidden=!st.running;if(st.url)open.href=st.url;}};
 const poll=()=>fetch('api/status').then(r=>r.json()).then(paint).catch(()=>{});
 poll();setInterval(poll,4000);
 for(const b of document.querySelectorAll('[data-run]'))b.addEventListener('click',async()=>{const problem=b.closest('.card').querySelector('[data-problem]');const said=b.textContent;problem.hidden=true;b.disabled=true;b.textContent='Starting';const r=await post('api/run/'+b.dataset.run).catch(()=>({ok:false,error:'The page lost its server. Call 100x-report and it starts again.'}));b.disabled=false;b.textContent=said;if(r.ok){window.open(r.url,'_blank');}else{problem.textContent=r.error||'It did not start.';const link=(href,text)=>{const a=document.createElement('a');a.href=href;a.target='_blank';a.rel='noopener';a.textContent=text;return a;};if(r.log){const a=link(r.log,'See the log');a.title=problem.textContent.replace(/^.* See /,'');problem.textContent=problem.textContent.replace(/ See .*$/,'')+' ';problem.append(a);}if(r.openAnyway)problem.append(' ',link(r.openAnyway,'Open it anyway'));problem.hidden=false;}poll();});
 for(const b of document.querySelectorAll('[data-stop]'))b.addEventListener('click',async()=>{await post('api/stop/'+b.dataset.stop);poll();});
}
"##;

fn script() -> String {
    format!("{SCRIPT_HEAD}{COPY_SCRIPT}{SCRIPT_TAIL}")
}

/// What an empty gallery says.
fn empty_words(window_label: &str, all: bool, building: usize) -> (String, String) {
    if all {
        let next = if building > 0 {
            format!(
                "The {} in progress below {} here when {}.",
                if building == 1 { "run" } else { "runs" },
                if building == 1 { "shows" } else { "show" },
                if building == 1 {
                    "it finishes"
                } else {
                    "they finish"
                }
            )
        } else {
            "Run the 100x skill with a brief in your agent app, and the run shows here when it finishes.".to_owned()
        };
        ("No finished runs yet.".to_owned(), next)
    } else {
        (
            format!("Nothing finished {window_label}."),
            "`100x-report all` shows older runs.".to_owned(),
        )
    }
}

pub fn empty_line(window_label: &str, all: bool, building: usize) -> String {
    let (head, next) = empty_words(window_label, all, building);
    format!("{head} {next}")
}

fn code_ticks(text: &str) -> String {
    Regex::new(r"`([^`]+)`")
        .expect("valid code ticks")
        .replace_all(text, "<code>$1</code>")
        .into_owned()
}

fn empty_panel(window_label: &str, all: bool, older_href: Option<&str>, building: usize) -> String {
    let (head, next) = empty_words(window_label, all, building);
    let second = match older_href {
        Some(href) if !all => format!(
            "<p><a href=\"{}\">Show every finished run</a></p>",
            esc(href)
        ),
        _ => format!("<p>{}</p>", code_ticks(&esc(&next))),
    };
    format!(
        "<div class=\"empty\"><p><b>{}</b></p>{second}</div>",
        esc(&head)
    )
}

fn progress_panel(unfinished: Option<&InProgress>) -> String {
    let Some(unfinished) = unfinished else {
        return String::new();
    };
    if unfinished.runs.is_empty() && unfinished.older == 0 {
        return String::new();
    }
    let row = |run: &ProgressRun| {
        let words = &run.words;
        format!(
            "<li{}><p><b>{}</b></p>{}<p class=\"quiet\">{}</p>{}<p>{}{}</p><p class=\"quiet\">{}</p></li>",
            if run.idle { " class=\"idle\"" } else { "" },
            esc(&run.title),
            run.what
                .as_ref()
                .map(|what| format!("<p>{}</p>", esc(what)))
                .unwrap_or_default(),
            esc(&words.state),
            run.stage
                .as_ref()
                .map(|stage| format!("<p>{}</p>", esc(stage)))
                .unwrap_or_default(),
            esc(&words.asks),
            words
                .judge
                .as_ref()
                .map(|judge| format!(" {}", esc(judge)))
                .unwrap_or_default(),
            code_ticks(&esc(&words.go))
        )
    };
    let head = if unfinished.runs.is_empty() {
        "Not finished".to_owned()
    } else {
        format!(
            "In progress. {} not finished",
            plural(unfinished.runs.len(), "run")
        )
    };
    let list = if unfinished.runs.is_empty() {
        String::new()
    } else {
        format!(
            "<ul>{}</ul>",
            unfinished.runs.iter().map(row).collect::<String>()
        )
    };
    let older = unfinished
        .older_words
        .as_ref()
        .map(|words| format!("<p class=\"quiet\">{}</p>", code_ticks(&esc(words))))
        .unwrap_or_default();
    format!(
        "<section class=\"progress\" aria-labelledby=\"progress-title\"><h2 id=\"progress-title\">{}</h2>{list}{older}</section>",
        esc(&head)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub ship: usize,
    pub fine: usize,
    pub dud: usize,
    pub look: usize,
    pub mockup: usize,
}

fn tally(entries: &[Value]) -> Tally {
    let mut counts = Tally::default();
    for entry in entries {
        match group(entry).as_str() {
            "ship" => counts.ship += 1,
            "fine" => counts.fine += 1,
            "dud" => counts.dud += 1,
            "look" => counts.look += 1,
            "mockup" => counts.mockup += 1,
            _ => {}
        }
    }
    counts
}

/// How the window reads in a sentence: "so far", "in the last hour", "in the last 18 hours".
pub fn window_words(hours: Option<f64>, all: bool) -> String {
    if all {
        return "so far".to_owned();
    }
    let Some(hours) = hours else {
        return "so far".to_owned();
    };
    if hours == 1.0 {
        "in the last hour".to_owned()
    } else {
        format!("in the last {} hours", fmt_number(hours))
    }
}

fn fmt_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

/// The line under the title, and the first line of the ranking in the terminal.
pub fn lede(entries: &[Value], label: &str) -> String {
    let counts = tally(entries);
    let words = [
        (counts.ship, "ready to ship".to_owned()),
        (counts.fine, "fine".to_owned()),
        (counts.dud, "needing work".to_owned()),
        (counts.look, "to look at first".to_owned()),
        (
            counts.mockup,
            if counts.mockup == 1 {
                "mockup".to_owned()
            } else {
                "mockups".to_owned()
            },
        ),
    ];
    let said = words
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} {label}{}.{}",
        plural(entries.len(), "prototype"),
        if entries.len() > 1 {
            ", ranked by the builder's word"
        } else {
            ""
        },
        if said.is_empty() {
            String::new()
        } else {
            format!(" {said}.")
        }
    )
}

/// A page opened from a file cannot start anything, so its button copies.
pub const COPY_ONLY: &str = "This page copies each run command. The page that `100x-report` opens in your browser has a Run button.";

fn left_out_line(count: usize) -> String {
    if count == 0 {
        return String::new();
    }
    format!(
        "{} finished run{} left out of this page because {} record{} damaged. `100x report` in a terminal names {}.",
        count,
        if count == 1 { " is" } else { "s are" },
        if count == 1 { "its" } else { "their" },
        if count == 1 { " is" } else { "s are" },
        if count == 1 { "it" } else { "them" }
    )
}

fn filter_buttons(entries: &[Value]) -> String {
    let mut filed: Vec<(String, usize)> = Vec::new();
    for entry in entries {
        let key = filing(entry);
        match filed.iter_mut().find(|(seen, _)| *seen == key) {
            Some((_, count)) => *count += 1,
            None => filed.push((key, 1)),
        }
    }
    let mut reasons: Vec<(&str, usize)> = REASON_KINDS
        .iter()
        .filter_map(|kind| {
            filed
                .iter()
                .find(|(key, _)| key == kind)
                .map(|(_, count)| (*kind, *count))
        })
        .collect();
    reasons.sort_by(|a, b| b.1.cmp(&a.1));
    let mut keys: Vec<String> = reasons.iter().map(|(kind, _)| (*kind).to_owned()).collect();
    for word in ["ship", "fine", "dud", "mockup"] {
        if filed.iter().any(|(key, _)| key == word) {
            keys.push(word.to_owned());
        }
    }
    keys.into_iter()
        .map(|key| {
            let count = filed
                .iter()
                .find(|(seen, _)| *seen == key)
                .map(|(_, count)| *count)
                .unwrap_or(0);
            format!(
                "<button type=\"button\" data-filter=\"{key}\" aria-pressed=\"false\">{} {count}</button>",
                filing_words(&key)
            )
        })
        .collect()
}

pub struct GalleryOptions<'a> {
    pub mode: &'a str,
    pub generated_at: DateTime<Utc>,
    pub window_label: &'a str,
    pub all: bool,
    pub older_href: Option<&'a str>,
    pub left_out: usize,
    pub in_progress: Option<&'a InProgress>,
}

impl Default for GalleryOptions<'_> {
    fn default() -> Self {
        Self {
            mode: "static",
            generated_at: Utc::now(),
            window_label: "",
            all: false,
            older_href: None,
            left_out: 0,
            in_progress: None,
        }
    }
}

/// The whole page, from the ranked entries and the progress panel's runs.
pub fn render_gallery(entries: &[Value], options: &GalleryOptions<'_>) -> String {
    let entries: Vec<Value> = entries.iter().map(modern).collect();
    let filters = if entries.is_empty() {
        String::new()
    } else {
        format!(
            "<div class=\"bar\"><div class=\"filters\" role=\"group\" aria-label=\"Filter by what to look at first\"><button type=\"button\" data-filter=\"all\" aria-pressed=\"true\">All {}</button>{}</div><p class=\"shown\" role=\"status\"></p></div>",
            entries.len(),
            filter_buttons(&entries)
        )
    };
    let how = if !entries.is_empty()
        && options.mode == "static"
        && entries.iter().any(|entry| {
            entry
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|url| !url.is_empty())
        }) {
        format!("<p class=\"how\">{}</p>", code_ticks(&esc(COPY_ONLY)))
    } else {
        String::new()
    };
    let building = options
        .in_progress
        .map(|progress| progress.runs.len())
        .unwrap_or(0);
    let body = if entries.is_empty() {
        empty_panel(
            options.window_label,
            options.all,
            if options.mode == "serve" {
                Some("?all=1")
            } else {
                options.older_href
            },
            building,
        )
    } else {
        format!(
            "<div class=\"grid\">{}</div>",
            entries
                .iter()
                .enumerate()
                .map(|(index, entry)| card(entry, index, options.mode))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    let header = if entries.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"lede\">{}</p>",
            esc(&lede(&entries, options.window_label))
        )
    };
    let left_out = if options.left_out > 0 {
        format!(
            "<p class=\"lede left-out\">{}</p>",
            code_ticks(&esc(&left_out_line(options.left_out)))
        )
    } else {
        String::new()
    };
    let footer = format!(
        "{}{}<p class=\"meta\">Built {} by 100x.</p>",
        if entries.is_empty() {
            String::new()
        } else {
            format!(
                "<details class=\"ranked\"><summary>How 100x ranks them</summary><p>{}</p></details>",
                esc(RANKED_BY)
            )
        },
        how,
        esc(&when(
            &options
                .generated_at
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        ))
    );
    format!(
        "<!doctype html>
<html lang=\"en\">
<head>
<meta charset=\"utf-8\">
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">
<title>100x report</title>
<style>{}</style>
</head>
<body data-mode=\"{}\">
<main>
<header><h1>Report</h1>{header}{left_out}</header>
{filters}
{body}
{}
<footer>{footer}</footer>
</main>
<script>{}</script>
</body>
</html>
",
        style(),
        esc(options.mode),
        progress_panel(options.in_progress),
        script()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_and_breaking_follow_the_page_rules() {
        assert_eq!(esc("a&<>\"'"), "a&amp;&lt;&gt;&quot;&#39;");
        assert_eq!(breakable("a/b-c"), "a/<wbr>b-<wbr>c");
    }

    #[test]
    fn a_stored_reason_state_cannot_break_out_of_its_class() {
        let temp = tempfile::tempdir().expect("tempdir");
        let entry = |state: &str| {
            serde_json::json!({
                "id": "run1",
                "title": "A run",
                "path": temp.path(),
                "verdict": "ship",
                "finishedAt": "2026-11-15T03:00:00Z",
                "review": { "status": "reviewed", "rounds": {
                    "lastReady": false,
                    "why": [{ "title": "A reason", "state": state }]
                } }
            })
        };
        let normal = card(&entry("left"), 0, "open");
        assert!(normal.contains("class=\"state left\""), "{normal}");
        let hostile = card(&entry("\"><script>alert(1)</script>"), 0, "open");
        assert!(!hostile.contains("><script>alert(1)</script>"), "{hostile}");
    }

    #[test]
    fn only_a_local_http_server_is_startable() {
        assert!(startable_address("http://127.0.0.1:5173"));
        assert!(startable_address("https://localhost:3000/app"));
        assert!(startable_address("http://[::1]:8080"));
        // `new URL` lowercases the scheme and the host.
        assert!(startable_address("HTTP://LOCALHOST:3000/"));
        assert!(startable_address("Https://LocalHost/app"));
        // A port `new URL` cannot read makes the address unusable.
        assert!(!startable_address("http://localhost:99999/"));
        assert!(startable_address("http://localhost:0/"));
        assert!(!startable_address("https://example.com"));
        assert!(!startable_address("file:///tmp/a.html"));
        assert!(!startable_address("nope"));
    }

    #[test]
    fn a_folder_with_a_space_is_quoted_for_the_shell() {
        assert_eq!(shell_word("/tmp/app"), "/tmp/app");
        assert_eq!(shell_word("/tmp/app one"), "'/tmp/app one'");
        assert_eq!(shell_word("/tmp/it's"), "'/tmp/it'\\''s'");
    }

    #[test]
    fn a_file_url_encodes_what_node_path_to_file_url_encodes() {
        assert_eq!(
            file_url(Path::new("/tmp/a b#c%.png")),
            "file:///tmp/a%20b%23c%25.png"
        );
        assert_eq!(
            file_url(Path::new("/tmp/a(@)+,;=!$&*'~.png")),
            "file:///tmp/a(@)+,;=!$&*'%7E.png"
        );
        assert_eq!(
            file_url(Path::new("/tmp/a?[]{}|^`\"<>:\\x.png")),
            "file:///tmp/a%3F%5B%5D%7B%7D%7C%5E%60%22%3C%3E:%5Cx.png"
        );
        assert_eq!(file_url(Path::new("/tmp/ü.png")), "file:///tmp/%C3%BC.png");
        assert_eq!(
            file_url(Path::new("/tmp/a@b+c(d)e,f=g!$&'*;:_")),
            "file:///tmp/a@b+c(d)e,f=g!$&'*;:_"
        );
        assert_eq!(
            file_url(Path::new("/tmp/a~b?c[d]")),
            "file:///tmp/a%7Eb%3Fc%5Bd%5D"
        );
    }

    #[test]
    fn the_window_reads_in_a_sentence() {
        assert_eq!(window_words(None, true), "so far");
        assert_eq!(window_words(Some(1.0), false), "in the last hour");
        assert_eq!(window_words(Some(18.0), false), "in the last 18 hours");
    }

    #[test]
    fn the_lede_counts_each_run_once_under_its_one_word() {
        let entries = vec![
            serde_json::json!({ "verdict": "ship", "mustNotBreak": [{ "kind": "main-flow", "status": "pass" }], "review": { "status": "reviewed" } }),
            serde_json::json!({ "verdict": "fine", "mustNotBreak": [{ "kind": "main-flow", "status": "pass" }], "review": { "status": "reviewed" } }),
            serde_json::json!({ "verdict": "dud", "mustNotBreak": [{ "kind": "main-flow", "status": "pass" }], "review": { "status": "reviewed" } }),
        ];
        assert_eq!(
            lede(&entries, "so far"),
            "3 prototypes so far, ranked by the builder's word. 1 ready to ship, 1 fine, 1 needing work."
        );
    }

    #[test]
    fn an_empty_page_says_how_a_first_run_gets_here() {
        assert_eq!(
            empty_line("so far", true, 0),
            "No finished runs yet. Run the 100x skill with a brief in your agent app, and the run shows here when it finishes."
        );
        assert_eq!(
            empty_line("in the last 18 hours", false, 0),
            "Nothing finished in the last 18 hours. `100x-report all` shows older runs."
        );
    }
}
