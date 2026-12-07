// Modified for Distill by Samuel Fajreldines, 2026.
//! JSON state files: written whole or not at all, and read with a plain
//! message when the file is broken.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::Fail;

/// Writes `value` pretty-printed with a trailing newline, through a temporary
/// file and a rename, so a crash cannot leave half a file.
pub fn write(path: &Path, value: &Value) -> Result<(), Fail> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| Fail::at(path, error))?;
    }
    let temp = path.with_file_name(format!(
        "{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state"),
        std::process::id()
    ));
    let mut text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    text.push('\n');
    let result = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|error| Fail::at(path, error))
}

/// The upstream `badJson` message: which file, why, and the one way out.
pub fn bad_json(path: &Path, reason: &str, afterwards: &str) -> Fail {
    let file = path.display();
    Fail::new(format!(
        "Invalid JSON in {file}. {reason}. Fix the typo, or move the file aside with `mv {file} {file}.bad` and {afterwards}."
    ))
}

/// Reads a JSON file as any value, as `JSON.parse` sees it. A missing file is
/// `Ok(None)`; a file that does not parse is a failure naming the file, worded
/// the way Node words a syntax error.
pub fn read_value(path: &Path, afterwards: &str) -> Result<Option<Value>, Fail> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(bad_json(path, &error.to_string(), afterwards)),
    };
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(&text).map(Some).map_err(|error| {
        bad_json(
            path,
            &crate::config::json_error_reason(&error, &text),
            afterwards,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_error_names_the_file() {
        let error = Fail::at(
            Path::new("/tmp/run.json"),
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        );
        assert!(
            error.message.starts_with("cannot write /tmp/run.json."),
            "{}",
            error.message
        );
    }

    #[test]
    fn writes_whole_and_reads_back() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("a/run.json");
        write(&path, &serde_json::json!({"b": 1, "a": 2})).expect("write");
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.ends_with("}\n"));
        assert!(
            text.find("\"b\"") < text.find("\"a\""),
            "keeps insertion order"
        );
        let map = read_value(&path, "try again").expect("ok").expect("some");
        assert_eq!(map.get("a"), Some(&Value::from(2)));
        assert!(
            read_value(&temp.path().join("none.json"), "x")
                .expect("ok")
                .is_none()
        );
        fs::write(&path, "[1]").expect("write");
        assert_eq!(
            read_value(&path, "x").expect("ok"),
            Some(Value::Array(vec![Value::from(1)]))
        );
        fs::write(&path, "[1,]").expect("write");
        let shown = path.display();
        assert_eq!(
            read_value(&path, "x").expect_err("broken").message,
            format!(
                "Invalid JSON in {shown}. Unexpected token ']', \"[1,]\" is not valid JSON. Fix the typo, or move the file aside with `mv {shown} {shown}.bad` and x."
            )
        );
    }

    #[test]
    fn a_non_utf8_byte_is_replaced_not_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("run.json");
        fs::write(&path, b"{\"a\":\"\xff\"}").expect("write");
        let value = read_value(&path, "x").expect("ok").expect("some");
        assert_eq!(
            value.get("a").and_then(Value::as_str),
            Some("\u{FFFD}")
        );
    }

    #[test]
    fn a_directory_named_like_a_json_file_is_a_bad_json_failure() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("run.json");
        fs::create_dir_all(&path).expect("dir");
        let error = read_value(&path, "x").expect_err("bad");
        assert!(
            error.message.starts_with("Invalid JSON in"),
            "{}",
            error.message
        );
    }
}
