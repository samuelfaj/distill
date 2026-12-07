// Modified for Distill by Samuel Fajreldines, 2026.
//! JSON state files: written whole or not at all, and read with a plain
//! message when the file is broken.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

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

/// Reads a JSON object. A missing file is `Ok(None)`; a file that does not
/// parse, or holds anything but an object, is a failure naming the file.
pub fn read_object(path: &Path, afterwards: &str) -> Result<Option<Map<String, Value>>, Fail> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        Ok(other) => {
            let kind = match other {
                Value::Null => "null".to_owned(),
                Value::Array(_) => "an array".to_owned(),
                Value::String(_) => "a string".to_owned(),
                Value::Number(_) => "a number".to_owned(),
                Value::Bool(_) => "a boolean".to_owned(),
                Value::Object(_) => "an object".to_owned(),
            };
            Err(bad_json(
                path,
                &format!("The file holds {kind}, and this file is a JSON object"),
                afterwards,
            ))
        }
        Err(error) => Err(bad_json(path, &error.to_string(), afterwards)),
    }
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
        let map = read_object(&path, "try again").expect("ok").expect("some");
        assert_eq!(map.get("a"), Some(&Value::from(2)));
        assert!(
            read_object(&temp.path().join("none.json"), "x")
                .expect("ok")
                .is_none()
        );
        fs::write(&path, "[1]").expect("write");
        assert!(read_object(&path, "x").is_err());
    }
}
