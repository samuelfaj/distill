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

/// JavaScript `value.toFixed(digits)`: exact ties round away from zero, and
/// the result keeps every requested decimal place.
pub fn to_fixed(value: f64, digits: usize) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value < 0.0 { "-Infinity" } else { "Infinity" }.to_owned();
    }
    let negative = value < 0.0;
    let abs = value.abs();
    if abs >= 1e21 {
        return value.to_string();
    }
    let Ok(digits) = u32::try_from(digits) else {
        return value.to_string();
    };
    let Some(scale) = 10u128.checked_pow(digits) else {
        return value.to_string();
    };
    let bits = abs.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, power) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), exponent - 1075)
    };
    let Some(number) = (mantissa as u128).checked_mul(scale) else {
        return value.to_string();
    };
    let rounded = if power >= 0 {
        let Ok(shift) = u32::try_from(power) else {
            return value.to_string();
        };
        if shift >= u128::BITS {
            return value.to_string();
        }
        number << shift
    } else {
        let shift = (-power) as u32;
        if shift >= u128::BITS {
            0
        } else {
            let denominator = 1u128 << shift;
            let whole = number / denominator;
            let rest = number % denominator;
            if rest >= denominator - rest {
                whole + 1
            } else {
                whole
            }
        }
    };
    let mut text = rounded.to_string();
    if digits > 0 {
        let digits = digits as usize;
        if text.len() <= digits {
            text.insert_str(0, &"0".repeat(digits + 1 - text.len()));
        }
        let split = text.len() - digits;
        text.insert(split, '.');
    }
    if negative {
        text.insert(0, '-');
    }
    text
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
        to_fixed(minutes, 1)
    } else {
        to_fixed(minutes, 0)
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

    #[test]
    fn a_fixed_number_rounds_a_tie_up_and_keeps_its_places() {
        assert_eq!(to_fixed(12.5, 0), "13");
        assert_eq!(to_fixed(2.25, 1), "2.3");
        assert_eq!(to_fixed(0.0625, 3), "0.063");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(2.55, 1), "2.5");
        assert_eq!(to_fixed(2.0, 3), "2.000");
        assert_eq!(to_fixed(-0.004, 2), "-0.00");
        assert_eq!(to_fixed(-0.0, 2), "0.00");
        assert_eq!(duration(12.5), "13 min");
        assert_eq!(duration(2.25), "2.3 min");
    }
}
