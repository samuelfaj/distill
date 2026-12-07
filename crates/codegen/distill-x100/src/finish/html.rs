// Modified for Distill by Samuel Fajreldines, 2026.
//! The report as a page (upstream `lib/report-html.mjs`).

use serde_json::Value;

use crate::gallery::look_first::{JUDGE_SAID_NO, badge_words};
use crate::gallery::page::{COPY_SCRIPT, THEME, breakable, esc};
use crate::gallery::why_not::{Reason, reason_parts, shared_state};
use crate::words::{after_first_sentence, first_sentence, same_ground};

use super::report::{Badge, CheckRow, ReportModel};

const LABEL: [(&str, &str); 4] = [
    ("ship", "Ready to ship"),
    ("fine", "Fine"),
    ("dud", "Needs work"),
    ("look", "Look first"),
];

const CHIP: [(&str, &str); 3] = [("done", "Done"), ("dropped", "Dropped"), ("open", "Open")];

// Five sizes, each with a job: the title, the moment, a heading or the pitch, the text, and the small print.
const STYLE: &str = r#":root{--t-title:clamp(2rem,5vw,3.25rem);--t-moment:1.5rem;--t-head:1.25rem;--t-body:1rem;--t-small:.875rem}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--ink);font:var(--t-body)/1.55 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;overflow-wrap:anywhere}
main{max-width:960px;margin:0 auto;padding:40px 24px 80px;display:flex;flex-direction:column;gap:36px}
.top{display:grid;gap:28px 40px;grid-template-columns:minmax(0,1fr) minmax(0,320px);grid-template-areas:"intro hero" "go hero";align-items:start}
.top.bare{grid-template-columns:minmax(0,1fr);grid-template-areas:"intro" "go"}
.top>*{min-width:0}
.intro{grid-area:intro}.hero{grid-area:hero}.go{grid-area:go;display:flex;flex-direction:column;gap:28px}
.eyebrow{font:700 var(--t-small)/1 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.04em;color:var(--muted);margin:0 0 4px;display:flex;flex-wrap:wrap;align-items:center;gap:0 16px;min-height:44px}
.back{display:inline-flex;align-items:center;min-height:44px;color:var(--ink)}
h1{font:700 var(--t-title)/1.05 ui-serif,Georgia,"Times New Roman",serif;letter-spacing:-.02em;margin:0}
.badge,.chip{display:inline-block;font-weight:700;font-size:var(--t-small);letter-spacing:.04em;text-transform:uppercase;padding:2px 10px;border-radius:0;white-space:nowrap}
.badge{margin-top:12px;padding:4px 12px}
.ship{background:var(--ship-bg);color:var(--ship)}.fine,.look.warn{background:var(--fine-bg);color:var(--fine)}.dud,.look{background:var(--dud-bg);color:var(--dud)}
.done{background:var(--ship-bg);color:var(--ship)}.dropped{background:var(--fine-bg);color:var(--fine)}.open{background:var(--dud-bg);color:var(--dud)}
.pitch{font-size:var(--t-head);margin:16px 0 0;max-width:60ch}
.hero{margin:0;border:1px solid var(--line);border-radius:0;overflow:hidden;background:var(--line)}
.hero a{display:block;position:relative}
.hero img{display:block;width:100%;height:auto;max-height:520px;object-fit:cover;object-position:top center}
.full{position:absolute;right:10px;bottom:10px;padding:4px 10px;border-radius:0;background:var(--pick);color:var(--on-pick);font-size:var(--t-small);font-weight:700;pointer-events:none}
.hero.gone{display:flex;align-items:center;justify-content:center;min-height:200px;padding:24px;background:var(--panel);border-style:dashed;color:var(--muted);text-align:center}
h2{font:700 var(--t-head)/1.2 ui-serif,Georgia,serif;margin:0 0 12px}
p{margin:0}
.alert{border-left:6px solid var(--dud);background:var(--dud-bg);border-radius:0;padding:16px 20px}
.alert.warn{border-color:var(--fine);background:var(--fine-bg)}
.alert ul{max-width:none;font-weight:700}
.alert .reasons{font-weight:400;margin-top:6px}
.alert p.state{margin-top:6px;font-weight:400}
.alert p.state.left{font-weight:700}
.state{display:block;font-size:var(--t-small);color:var(--muted)}
.state.left{color:var(--dud);font-weight:700}
.momenttext{font-size:var(--t-moment);line-height:1.3;max-width:50ch}
.why{color:var(--muted);max-width:70ch}
code{font:var(--t-small)/1.5 ui-monospace,SFMono-Regular,Menlo,monospace;background:var(--panel);border:1px solid var(--line);border-radius:0;padding:2px 8px}
.run{margin-bottom:16px;max-width:70ch}.run code{display:block;overflow-wrap:anywhere;user-select:all}
ol,ul{margin:0;padding-left:1.25rem;display:flex;flex-direction:column;gap:6px;max-width:70ch}
.checks{display:grid;margin:0;border:1px solid var(--line);border-radius:0;background:var(--panel);overflow:hidden}
.checks div{display:grid;grid-template-columns:minmax(8rem,13rem) minmax(0,1fr);gap:4px 16px;padding:12px 16px;border-top:1px solid var(--line)}
.checks div:first-child{border-top:0}
.checks .bad{background:var(--dud-bg)}
.checks dt{color:var(--muted);font-size:var(--t-small)}
.checks dd{margin:0}
.checks .chip{margin-right:8px}
.asks{list-style:none;padding:0;max-width:none}
.asks li{display:flex;gap:12px;align-items:baseline}
.count{color:var(--muted);margin-bottom:12px}
details{border-top:1px solid var(--line);padding-top:8px}
summary{cursor:pointer;padding:10px 0;min-height:44px;display:flex;align-items:center;gap:8px}
summary::before{content:"\25B8";color:var(--muted)}
details[open]>summary::before{content:"\25BE"}
summary:focus-visible,a:focus-visible{outline:3px solid var(--ink);outline-offset:2px}
.meta{color:var(--muted);font-size:var(--t-small)}
a{color:inherit}
button{font:inherit;min-height:44px;padding:0 16px;border-radius:0;border:1px solid var(--pick);background:var(--pick);color:var(--on-pick);cursor:pointer;transition:opacity .15s ease-out}
button:hover{opacity:.85}
button:active{transform:translateY(1px)}
button:focus-visible{outline:3px solid var(--ink);outline-offset:2px}
.actions{display:flex;flex-wrap:wrap;align-items:center;gap:8px 16px;margin-bottom:16px}
.actions a{display:inline-flex;align-items:center;min-height:44px;padding:0 4px}
.hero a{display:block}
.hero a:focus-visible{outline-offset:-6px}
.checks details,.asksfold{border-top:0;padding-top:0}
.checks summary{padding:0;min-height:0;align-items:baseline}
.more p{margin:6px 0 0}
.asksfold{border-top:1px solid var(--line);padding-top:8px;margin-top:12px}
@media (max-width:700px){.top{grid-template-columns:minmax(0,1fr);grid-template-areas:"intro" "hero" "go"}.hero img{max-height:36vh}.checks div{grid-template-columns:minmax(0,1fr)}}
@media (prefers-reduced-motion:reduce){button{transition:none}button:active{transform:none}}
"#;

fn list(items: &[String], tag: &str) -> String {
    let body: String = items
        .iter()
        .map(|item| format!("<li>{item}</li>"))
        .collect();
    format!("<{tag}>{body}</{tag}>")
}

fn reason_list(reasons: &[Reason]) -> String {
    let together = shared_state(reasons);
    let items: Vec<String> = reasons
        .iter()
        .map(|reason| {
            let (title, after) = reason_parts(reason, None);
            format!(
                "{}{}",
                esc(&title),
                if !after.is_empty() && together.is_empty() {
                    format!(
                        "<span class=\"state {}\">{}</span>",
                        esc(&reason.state),
                        esc(&after)
                    )
                } else {
                    String::new()
                }
            )
        })
        .collect();
    let rendered = list(&items, "ul").replacen(
        "<ul>",
        "<ul class=\"reasons\" aria-label=\"Why not ready to ship\">",
        1,
    );
    let shared = if together.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"state {}\">{}</p>",
            esc(&reasons[0].state),
            esc(&together)
        )
    };
    format!("{rendered}{shared}")
}

const LEAD: usize = 220;

fn lead(text: &str) -> String {
    if text.chars().count() <= LEAD {
        return esc(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let head: String = match chars[..=LEAD].iter().rposition(|c| *c == ' ') {
        Some(at) if at > LEAD / 2 => chars[..at].iter().collect(),
        _ => chars[..LEAD].iter().collect(),
    };
    let head = head.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
    format!(
        "<details class=\"more\"><summary>{}…</summary><p>{}</p></details>",
        esc(head),
        esc(text)
    )
}

fn row(row: &CheckRow) -> String {
    let mark = row.badge.as_ref().map_or(String::new(), |badge: &Badge| {
        format!(
            "<span class=\"chip {}\">{}</span>",
            esc(&badge.tone),
            esc(&badge.text)
        )
    });
    let open = match (&row.link, &row.link_text) {
        (Some(href), Some(text)) => format!(" <a href=\"{}\">{}</a>", esc(href), esc(text)),
        _ => String::new(),
    };
    format!(
        "<div{}><dt>{}</dt><dd>{mark}{}{open}</dd></div>",
        if row.badge.as_ref().is_some_and(|badge| badge.tone == "dud") {
            " class=\"bad\""
        } else {
            ""
        },
        esc(&row.label),
        lead(&row.text)
    )
}

fn ask_line(ask: &Value, text: &str) -> String {
    let status = ask.get("status").and_then(Value::as_str).unwrap_or("");
    let chip = CHIP
        .iter()
        .find(|(key, _)| *key == status)
        .map(|(_, words)| *words)
        .map(str::to_owned)
        .unwrap_or_else(|| esc(status));
    format!(
        "<li><span class=\"chip {}\">{}</span><span>{}</span></li>",
        esc(status),
        chip,
        esc(text)
    )
}

fn ask_item(ask: &Value) -> String {
    ask_line(ask, ask.get("text").and_then(Value::as_str).unwrap_or(""))
}

fn without_evidence(ask: &Value) -> String {
    let text = ask.get("text").and_then(Value::as_str).unwrap_or("");
    let trimmed = match text.find("(evidence:") {
        Some(at) if text.trim_end().ends_with(')') => text[..at].trim_end(),
        _ => text,
    };
    ask_line(ask, trimmed)
}

fn asks_section(asks: &[Value], closed: usize) -> String {
    if asks.is_empty() {
        return String::new();
    }
    let count = format!("<p class=\"count\">{closed} of {} closed.</p>", asks.len());
    if asks.len() <= 3 {
        let items: String = asks.iter().map(ask_item).collect();
        return format!(
            "<section id=\"asks\"><h2>Asks</h2>{count}<ul class=\"asks\">{items}</ul></section>"
        );
    }
    let loose: Vec<&Value> = asks
        .iter()
        .filter(|ask| ask.get("status").and_then(Value::as_str) != Some("done"))
        .collect();
    let loose = if loose.is_empty() {
        String::new()
    } else {
        let items: String = loose.into_iter().map(ask_item).collect();
        format!("<ul class=\"asks\">{items}</ul>")
    };
    let all: String = asks.iter().map(without_evidence).collect();
    format!(
        "<section id=\"asks\"><h2>Asks</h2>{count}{loose}<details class=\"asksfold\"><summary>All {} asks</summary><ul class=\"asks\">{all}</ul><p class=\"meta\">What each one rests on is in <a href=\"REPORT.md\">REPORT.md</a>, next to this page.</p></details></section>",
        asks.len()
    )
}

fn what_it_is(run: &Value) -> String {
    let pitch = run.get("pitch").and_then(Value::as_str).unwrap_or("");
    let moment = run.get("moment").and_then(Value::as_str).unwrap_or("");
    let more = after_first_sentence(pitch);
    let mut parts = vec![first_sentence(pitch)];
    if !more.is_empty() && !same_ground(&more, moment) {
        parts.push(more);
    }
    parts.join(" ")
}

fn label(verdict: &str) -> String {
    LABEL
        .iter()
        .find(|(key, _)| *key == verdict)
        .map(|(_, words)| *words)
        .unwrap_or(verdict)
        .to_owned()
}

/// The report as a page: the markdown's words and order, with what would stop the reader red and first.
pub fn render(model: &ReportModel, gallery: &str, hero: Option<&str>, hero_gone: bool) -> String {
    let run = &model.run;
    let unfinished = run
        .get("verdict")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty);
    let title = run
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if unfinished {
                model.name.clone()
            } else {
                "Untitled".to_owned()
            }
        });
    let verdict = if !model.alerts.is_empty()
        && !unfinished
        && run.get("verdict").and_then(Value::as_str) != Some("dud")
    {
        "look".to_owned()
    } else {
        run.get("verdict")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned()
    };
    let verdict_words = if verdict == "look" {
        model
            .worst
            .and_then(badge_words)
            .map(str::to_owned)
            .unwrap_or_else(|| label(&verdict))
    } else {
        label(&verdict)
    };
    let open = run
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(|url| format!("<a href=\"{}\">Then open {}</a>", esc(url), esc(url)))
        .unwrap_or_default();
    let picture = match hero {
        Some(hero) => format!(
            "<figure class=\"hero\"><a href=\"{}\"><img src=\"{}\" alt=\"{}\"><span class=\"full\">See it full size</span></a></figure>",
            esc(hero),
            esc(hero),
            esc(&format!(
                "Screenshot of {}",
                run.get("title").and_then(Value::as_str).unwrap_or("the prototype")
            ))
        ),
        None if hero_gone => {
            "<figure class=\"hero gone\"><p>The picture is not in the run folder any more.</p></figure>"
                .to_owned()
        }
        None => String::new(),
    };
    let pitch = run.get("pitch").and_then(Value::as_str).unwrap_or("");
    let pitch = if pitch.is_empty() {
        String::new()
    } else {
        format!("<p class=\"pitch\">{}</p>", esc(&what_it_is(run)))
    };
    let alert = if unfinished {
        "<p class=\"why\">This run has not finished, so most of this page is still empty. It fills in when the run does.</p>".to_owned()
    } else if model.alerts.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = model
            .alerts
            .iter()
            .map(|alert| {
                format!(
                    "{}{}",
                    esc(alert),
                    if alert == JUDGE_SAID_NO && !model.reasons.is_empty() {
                        reason_list(&model.reasons)
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        format!(
            "<section class=\"alert{}\" id=\"look-first\" role=\"note\" aria-label=\"Look first\">{}</section>",
            if model.tone == "warn" { " warn" } else { "" },
            list(&items, "ul")
        )
    };
    let moment = run
        .get("moment")
        .and_then(Value::as_str)
        .filter(|moment| !moment.is_empty());
    let moment_section = if moment.is_some() || !unfinished {
        format!(
            "<section><h2>The moment</h2><p class=\"momenttext\">{}</p></section>",
            esc(moment.unwrap_or("not named"))
        )
    } else {
        String::new()
    };
    let command = model.command.as_deref().or_else(|| {
        run.get("runCmd")
            .and_then(Value::as_str)
            .filter(|command| !command.is_empty())
    });
    let run_section = if command.is_some() || !unfinished {
        let shown = command.unwrap_or("unknown");
        let actions = if model.command.is_some() || !open.is_empty() {
            let copy = model.command.as_ref().map_or(String::new(), |command| {
                format!(
                    "<button type=\"button\" data-copy=\"{}\">Copy run command</button>",
                    esc(command)
                )
            });
            format!("<p class=\"actions\">{copy}{open}</p>")
        } else {
            String::new()
        };
        let steps: Vec<String> = run
            .get("tryFirst")
            .and_then(Value::as_array)
            .filter(|steps| !steps.is_empty())
            .map(|steps| {
                steps
                    .iter()
                    .map(|step| breakable(step.as_str().unwrap_or("")))
                    .collect()
            })
            .unwrap_or_default();
        let try_first = if steps.is_empty() {
            String::new()
        } else {
            format!("<h2>Try first</h2>{}", list(&steps, "ol"))
        };
        format!(
            "<section><h2>Run it</h2><p class=\"run\"><code data-command>{}</code></p>{actions}{try_first}</section>",
            esc(shown)
        )
    } else {
        String::new()
    };
    let why = run
        .get("verdictWhy")
        .and_then(Value::as_str)
        .filter(|why| !why.is_empty())
        .map(|why| {
            format!(
                "<section><h2>Why this verdict</h2><p class=\"why\">{}</p></section>",
                esc(why)
            )
        })
        .unwrap_or_default();
    let table: String = model.table.iter().map(row).collect();
    let asks = asks_section(&model.asks, model.closed);
    let features = run
        .get("features")
        .and_then(Value::as_array)
        .filter(|features| !features.is_empty())
        .map(|features| {
            let items: Vec<String> = features
                .iter()
                .map(|feature| {
                    format!(
                        "<b>{}</b>. {}",
                        esc(feature.get("name").and_then(Value::as_str).unwrap_or("")),
                        breakable(feature.get("cutHint").and_then(Value::as_str).unwrap_or(""))
                    )
                })
                .collect();
            format!(
                "<section id=\"features\"><h2>Features and how to cut them</h2>{}</section>",
                list(&items, "ul")
            )
        })
        .unwrap_or_default();
    let next_asks = run
        .get("nextAsks")
        .and_then(Value::as_array)
        .filter(|asks| !asks.is_empty())
        .map(|asks| {
            let items: Vec<String> = asks
                .iter()
                .map(|ask| esc(ask.as_str().unwrap_or("")))
                .collect();
            format!(
                "<section><h2>Next likely asks</h2>{}</section>",
                list(&items, "ul")
            )
        })
        .unwrap_or_default();
    let trail = if model.rows.is_empty() {
        String::new()
    } else {
        let shown = model.rows.len().min(10);
        let items: Vec<String> = model
            .rows
            .iter()
            .rev()
            .take(10)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|row| {
                format!(
                    "{}. {} ({})",
                    esc(row.get("phase").map(String::as_str).unwrap_or("")),
                    esc(row.get("decision").map(String::as_str).unwrap_or("")),
                    esc(row.get("result").map(String::as_str).unwrap_or(""))
                )
            })
            .collect();
        format!(
            "<details><summary>Trail. {} decisions in .100x/decisions.tsv, the last {shown} here</summary>{}</details>",
            model.rows.len(),
            list(&items, "ul")
        )
    };
    let tags = if model.tags.is_empty() {
        String::new()
    } else {
        format!("Stage tags {}. ", esc(&model.tags.join(", ")))
    };
    let badge = if unfinished {
        "<span class=\"badge fine\">Not finished</span>".to_owned()
    } else {
        format!(
            "<span class=\"badge {}{}\">{}</span>",
            esc(&verdict),
            if verdict == "look" && model.tone == "warn" {
                " warn"
            } else {
                ""
            },
            esc(&verdict_words)
        )
    };
    let back = if gallery.is_empty() {
        String::new()
    } else {
        format!(
            "<a class=\"back\" href=\"{}\">All finished runs</a>",
            esc(gallery)
        )
    };
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{}. 100x report</title>
<style>{}
{}</style>
</head>
<body>
<main>
<div class="top{}">
<header class="intro"><p class="eyebrow"><span>100x report</span>{back}</p><h1>{}</h1>{badge}{pitch}</header>
{picture}
<div class="go">
{alert}
{moment_section}
{run_section}
{why}
</div>
</div>
<section id="checks"><h2>Checks</h2><dl class="checks">{table}</dl></section>
{asks}
{features}
{next_asks}
{trail}
<p class="meta">{tags}Built by 100x.</p>
</main>
<script>{copy_script}</script>
</body>
</html>
"#,
        esc(&title),
        THEME,
        STYLE,
        if picture.is_empty() { " bare" } else { "" },
        esc(&title),
        copy_script = COPY_SCRIPT
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_evidence_is_cut_from_the_first_mention() {
        let ask = json!({
            "text": "A (evidence: a) and B (evidence: b)",
            "status": "done"
        });
        let html = without_evidence(&ask);
        assert!(html.contains("<span>A</span>"), "{html}");
        assert!(!html.contains("and B"), "{html}");
    }
}
