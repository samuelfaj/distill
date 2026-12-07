// Modified for Distill by Samuel Fajreldines, 2026.
//! The words a count or a time is printed in, once, so the report, the status
//! page, the terminal and the pictures cannot disagree (upstream
//! `lib/eval/words.mjs`).

use std::path::Path;

use serde_json::{Value, json};

/// A number as JavaScript writes it in JSON: a whole number has no decimal part.
pub fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// `1 run`, `2 runs`.
pub fn plural(count: usize, one: &str) -> String {
    plural_many(count, one, &format!("{one}s"))
}

/// `1 file`, `2 files` with an irregular `many`.
pub fn plural_many(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// `is` or `are` for the same count.
pub fn are(count: usize) -> &'static str {
    if count == 1 { "is" } else { "are" }
}

fn trimmed(text: String) -> String {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// A run that took seconds says seconds. A run that took minutes says
/// minutes, to one place at most.
pub fn duration(minutes: f64) -> String {
    if !minutes.is_finite() {
        return "not recorded".to_owned();
    }
    if minutes < 1.0 {
        let seconds = (minutes * 60.0).round();
        return if seconds < 1.0 {
            "under 1 s".to_owned()
        } else {
            format!("{} s", seconds as i64)
        };
    }
    let text = if minutes < 10.0 {
        format!("{minutes:.1}")
    } else {
        format!("{minutes:.0}")
    };
    format!("{} min", trimmed(text))
}

/// A long sentence broken at spaces for a terminal, every line after the
/// first indented.
pub fn wrap(text: &str, width: usize, indent: &str) -> String {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace().filter(|word| !word.is_empty()) {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(line.clone());
            line = word.to_owned();
        } else if line.is_empty() {
            line = word.to_owned();
        } else {
            line.push(' ');
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            if index == 0 {
                line.clone()
            } else {
                format!("{indent}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn shell_safe(text: &str) -> bool {
    if text.starts_with('~') {
        return false;
    }
    !text.is_empty()
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || c == '_'
                || matches!(c, '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '~' | '-')
        })
}

/// A path as a shell would need it written, so a command printed here can be
/// pasted as it stands.
pub fn shell_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    };
    if shell_safe(&text) {
        text
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals_are_and_shell_paths_read_as_upstream() {
        assert_eq!(plural(1, "run"), "1 run");
        assert_eq!(plural(2, "file"), "2 files");
        assert_eq!(are(1), "is");
        assert_eq!(are(2), "are");
        assert_eq!(duration(0.5), "30 s");
        assert_eq!(duration(0.001), "under 1 s");
        assert_eq!(duration(10.25), "10 min");
        assert_eq!(duration(5.249), "5.2 min");
        assert_eq!(duration(f64::NAN), "not recorded");
        assert_eq!(
            wrap("one two three four", 9, "  "),
            "one two\n  three\n  four"
        );
        assert_eq!(shell_path(Path::new("/tmp/a b")), "'/tmp/a b'");
        assert_eq!(shell_path(Path::new("/tmp/a")), "/tmp/a");
        assert_eq!(shell_path(Path::new("~x")), "'~x'");
    }
}
