// Modified for Distill by Samuel Fajreldines, 2026.
//! The contact sheet a person opens (upstream `lib/matrix.mjs`).

use serde_json::Value;

use crate::words::plural;

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn size_words(viewport: &Value) -> String {
    let name = viewport["name"].as_str().unwrap_or_default();
    let words = match name {
        "phone-se" => "Small phone",
        "phone-small" => "Phone, small",
        "phone" => "Phone",
        "phone-large" => "Large phone",
        "phone-landscape" => "Phone on its side",
        "phone-small-landscape" => "Small phone on its side",
        "fold-narrow" => "Folded phone",
        "tablet" => "Tablet",
        "tablet-landscape" => "Tablet on its side",
        "short-desktop" => "Short laptop screen",
        "laptop" => "Laptop",
        "desktop" => "Desktop",
        "desktop-hd" => "Large desktop",
        "desktop-qhd" => "Very large desktop",
        "ultrawide" => "Ultrawide screen",
        _ => "Custom size",
    };
    let width = viewport["width"].as_u64().unwrap_or(0);
    let height = viewport["height"].as_u64().unwrap_or(0);
    format!("{words}, {width} by {height}")
}

fn state_words(name: &str) -> String {
    if name == "initial" {
        return "first screen".to_owned();
    }
    let mut out = String::with_capacity(name.len());
    let mut in_separator = false;
    for character in name.chars() {
        if character == '-' || character == '_' {
            if !in_separator {
                out.push(' ');
            }
            in_separator = true;
        } else {
            out.push(character);
            in_separator = false;
        }
    }
    out
}

const SHEET_STYLE: &str = r###":root{color-scheme:light dark;--bg:#f4f1ea;--panel:#fffdf8;--ink:#1b1a17;--muted:#645f55;--line:#ddd7c9;--bad:#a3281f}
@media (prefers-color-scheme:dark){:root{--bg:#121110;--panel:#1b1a18;--ink:#f1eee6;--muted:#a8a294;--line:#2d2b27;--bad:#ff9d94}}
*{box-sizing:border-box}
body{margin:0;padding:24px;background:var(--bg);color:var(--ink);font:16px/1.5 ui-sans-serif,system-ui,-apple-system,"Segoe UI",sans-serif;overflow-wrap:anywhere}
h1{font:700 1.5rem/1.2 ui-serif,Georgia,"Times New Roman",serif;margin:0 0 4px}
.target,.sum{margin:0;color:var(--muted);font-size:.875rem}
.sum{margin:4px 0 20px}
main{display:grid;gap:16px;grid-template-columns:repeat(auto-fill,minmax(min(100%,20rem),1fr));align-items:start}
figure{margin:0;min-width:0}
figure a{display:block}
img{display:block;width:100%;height:auto;max-height:80vh;object-fit:contain;background:var(--panel);border:1px solid var(--line);border-radius:0}
figcaption{padding-top:6px;color:var(--muted);font-size:.875rem}
figcaption strong{color:var(--ink)}
.bad{color:var(--bad);font-weight:700}
a{color:inherit}
a:focus-visible{outline:3px solid var(--ink);outline-offset:2px}"###;

/// The HTML contact sheet for a result.
pub fn contact_sheet(result: &Value) -> String {
    let viewports = result["viewports"].as_array().cloned().unwrap_or_default();
    let mut shots = Vec::new();
    for viewport in &viewports {
        for state in viewport["states"].as_array().into_iter().flatten() {
            if state["shot"].as_str().is_some_and(|shot| !shot.is_empty()) {
                shots.push((viewport.clone(), state.clone()));
            }
        }
    }
    let count = |key: &str| -> i64 {
        viewports
            .iter()
            .flat_map(|viewport| viewport["states"].as_array().into_iter().flatten())
            .map(|state| state["counts"][key].as_i64().unwrap_or(0))
            .sum()
    };
    let cards: Vec<String> = shots
        .iter()
        .map(|(viewport, state)| {
            let words = format!("{}, {}", size_words(viewport), state_words(state["name"].as_str().unwrap_or_default()));
            let broken = state["counts"]["broken"].as_i64().unwrap_or(0);
            let weak = state["counts"]["weak"].as_i64().unwrap_or(0);
            let bad = if broken != 0 { " class=\"bad\"" } else { "" };
            let counts = format!("<span{bad}>{broken} broken</span>, {weak} weak");
            let shot = escape_html(state["shot"].as_str().unwrap_or_default());
            format!(
                "<figure><a href=\"{shot}\"><img src=\"{shot}\" alt=\"{}\" loading=\"lazy\"></a><figcaption><strong>{}</strong><br>{}. {counts}</figcaption></figure>",
                escape_html(&words),
                escape_html(&size_words(viewport)),
                escape_html(&state_words(state["name"].as_str().unwrap_or_default())),
            )
        })
        .collect();
    let mut names = Vec::new();
    for (_, state) in &shots {
        let name = state["name"].as_str().unwrap_or_default().to_owned();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let lost = viewports
        .iter()
        .filter(|viewport| {
            !viewport["states"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|state| state["shot"].as_str().is_some_and(|shot| !shot.is_empty()))
        })
        .count();
    let target = escape_html(result["target"].as_str().unwrap_or_default());
    let lost_line = if lost > 0 {
        format!(
            " {} could not be opened, so {} no picture.",
            plural(lost, "size"),
            if lost == 1 { "it has" } else { "they have" }
        )
    } else {
        String::new()
    };
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Screen sizes</title>
<style>{SHEET_STYLE}</style>
</head>
<body>
<h1>Screen sizes</h1>
<p class="target" title="{target}">{target}</p>
<p class="sum">{broken} broken, {weak} weak, across {sizes} and {states}.{lost_line} Open a picture to see it full size.</p>
<main>{cards}</main>
</body>
</html>
"#,
        broken = count("broken"),
        weak = count("weak"),
        sizes = plural(viewports.len(), "size"),
        states = plural(names.len(), "state"),
        cards = cards.join("\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_sheet_names_each_size_in_words_and_counts_its_states() {
        let result = json!({
            "target": "file:///tmp/a&b.html",
            "viewports": [{
                "id": "phone-320x568-2x",
                "name": "phone-se",
                "width": 320,
                "height": 568,
                "dpr": 2,
                "touch": true,
                "states": [{
                    "name": "initial",
                    "shot": "phone-320x568-2x__initial.png",
                    "counts": {"broken": 0, "weak": 0, "info": 0},
                    "findings": []
                }]
            }]
        });
        let html = contact_sheet(&result);
        assert!(html.contains("<h1>Screen sizes</h1>"));
        assert!(html.contains("title=\"file:///tmp/a&amp;b.html\""));
        assert!(html.contains("Small phone, 320 by 568"));
        assert!(html.contains("first screen. <span>0 broken</span>, 0 weak"));
        assert!(html.contains("0 broken, 0 weak, across 1 size and 1 state."));
    }
}
