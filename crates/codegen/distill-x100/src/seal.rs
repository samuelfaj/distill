// Modified for Distill by Samuel Fajreldines, 2026.
//! Signatures for what 100x measures itself (`matrix.json.seal`): an
//! HMAC-SHA256 with a key kept in the global folder, so a number typed by hand
//! has no valid signature. It cannot stop someone who signs a file on purpose.

use std::fs;
use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::Fail;

fn key_file(global: &Path) -> PathBuf {
    global.join("audit.key")
}

fn random_hex() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The signing key, created on first use when `create` is set. An empty or
/// unreadable key file is no key, never a key of length zero.
pub fn signing_key(global: &Path, create: bool) -> Result<Option<String>, Fail> {
    if let Some(key) = read_key(global) {
        return Ok(Some(key));
    }
    if !create {
        return Ok(None);
    }
    let key = random_hex();
    // A name of its own per thread: two subagents that finish together must
    // never link each other's temporary file into place.
    let nonce: u32 = rand::random();
    let temp = global.join(format!("audit.key.{}.{nonce:08x}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(global)?;
        write_private(&temp, &format!("{key}\n"))?;
        fs::hard_link(&temp, key_file(global))
    })();
    let _ = fs::remove_file(&temp);
    match result {
        // The link succeeded, so this process's key is in the file; read it
        // back for the caller, as upstream returns what is now saved.
        Ok(()) => Ok(Some(read_key(global).unwrap_or(key))),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another process wrote the key first; use that one when it is readable.
            read_key(global)
                .map(Some)
                .ok_or_else(|| key_failure(global, &error))
        }
        Err(error) => Err(key_failure(global, &error)),
    }
}

fn read_key(global: &Path) -> Option<String> {
    fs::read_to_string(key_file(global))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|key| !key.is_empty())
}

/// The upstream message for a key that cannot be saved.
fn key_failure(global: &Path, error: &std::io::Error) -> Fail {
    Fail::new(format!(
        "100x could not save its signing key in {} ({}). It signs what its tools measure, and finish refuses a run that is not signed. Make that folder writable, or set X100_HOME to one that is.",
        global.display(),
        error_code(error)
    ))
}

/// The OS error code Node reports as `error.code`, such as `EACCES`; the
/// message itself when the error carries no code.
pub(crate) fn error_code(error: &std::io::Error) -> String {
    #[cfg(unix)]
    if let Some(code) = error.raw_os_error() {
        // errno values for the errors a key write can hit. The first group is
        // the same number on Linux and macOS; the rest differ by platform.
        let name = match code {
            1 => "EPERM",
            2 => "ENOENT",
            5 => "EIO",
            13 => "EACCES",
            17 => "EEXIST",
            20 => "ENOTDIR",
            21 => "EISDIR",
            24 => "EMFILE",
            28 => "ENOSPC",
            30 => "EROFS",
            // These numbers differ between Linux and macOS.
            #[cfg(target_os = "linux")]
            36 => "ENAMETOOLONG",
            #[cfg(target_os = "linux")]
            40 => "ELOOP",
            #[cfg(target_os = "linux")]
            122 => "EDQUOT",
            #[cfg(target_os = "macos")]
            63 => "ENAMETOOLONG",
            #[cfg(target_os = "macos")]
            62 => "ELOOP",
            #[cfg(target_os = "macos")]
            69 => "EDQUOT",
            _ => return error.to_string(),
        };
        return name.to_owned();
    }
    error.to_string()
}

#[cfg(unix)]
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    fs::write(path, text)
}

/// Hex HMAC-SHA256 of `content` under `key`.
pub fn sign(content: &[u8], key: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(content);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn seal_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".seal");
    PathBuf::from(name)
}

/// Writes `<file>.seal` beside `file`.
pub fn seal_file(global: &Path, file: &Path) -> Result<(), Fail> {
    let Some(key) = signing_key(global, true)? else {
        return Err(Fail::new(format!(
            "100x has no signing key in {}. It signs what its tools measure, and finish refuses a run that is not signed. Make that folder writable, or set X100_HOME to one that is.",
            global.display()
        )));
    };
    let content = fs::read(file).map_err(|error| Fail::at(file, error))?;
    let seal = seal_path(file);
    fs::write(&seal, format!("{}\n", sign(&content, &key)))
        .map_err(|error| Fail::at(&seal, error))?;
    Ok(())
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether the seal beside `file` has the shape of a signature. It says nothing about whose key made it.
pub fn seal_has_shape(file: &Path) -> bool {
    fs::read_to_string(seal_path(file)).is_ok_and(|text| is_hex64(text.trim()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealState {
    Missing,
    Unsigned,
    Ok,
}

impl SealState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Unsigned => "unsigned",
            Self::Ok => "ok",
        }
    }
}

/// `missing` (no file), `unsigned` (the tool did not write it, or it changed since) or `ok`.
pub fn seal_state(global: &Path, file: &Path) -> SealState {
    let Ok(content) = fs::read(file) else {
        return SealState::Missing;
    };
    let Ok(Some(key)) = signing_key(global, false) else {
        return SealState::Unsigned;
    };
    let Ok(given) = fs::read_to_string(seal_path(file)) else {
        return SealState::Unsigned;
    };
    let given = given.trim();
    if !is_hex64(given) {
        return SealState::Unsigned;
    }
    let expected = sign(&content, &key);
    // Constant-time compare of two equal-length hex strings.
    let differ = given
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if differ == 0 {
        SealState::Ok
    } else {
        SealState::Unsigned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_write_failures_report_the_errno_name_not_the_raw_message() {
        for (code, name) in [(5, "EIO"), (24, "EMFILE")] {
            assert_eq!(
                error_code(&std::io::Error::from_raw_os_error(code)),
                name,
                "{code}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_errno_names_that_differ_by_platform_match_macos() {
        for (code, name) in [(63, "ENAMETOOLONG"), (62, "ELOOP"), (69, "EDQUOT")] {
            assert_eq!(
                error_code(&std::io::Error::from_raw_os_error(code)),
                name,
                "{code}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_errno_names_that_differ_by_platform_match_linux() {
        for (code, name) in [(36, "ENAMETOOLONG"), (40, "ELOOP"), (122, "EDQUOT")] {
            assert_eq!(
                error_code(&std::io::Error::from_raw_os_error(code)),
                name,
                "{code}"
            );
        }
    }

    #[test]
    fn a_sealed_file_is_ok_until_it_changes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let file = temp.path().join("matrix.json");
        assert_eq!(seal_state(&global, &file), SealState::Missing);
        fs::write(&file, "{}").expect("write");
        assert_eq!(seal_state(&global, &file), SealState::Unsigned);
        seal_file(&global, &file).expect("seal");
        assert!(seal_has_shape(&file));
        assert_eq!(seal_state(&global, &file), SealState::Ok);
        fs::write(&file, "{\"broken\":0}").expect("write");
        assert_eq!(seal_state(&global, &file), SealState::Unsigned);
    }

    #[test]
    fn an_empty_key_file_is_no_key_and_nothing_is_signed_with_it() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        fs::write(key_file(&global), "").expect("empty key");
        let file = temp.path().join("matrix.json");
        fs::write(&file, "{}").expect("write");
        fs::write(seal_path(&file), format!("{}\n", sign(b"{}", ""))).expect("seal");
        assert_eq!(signing_key(&global, false).expect("read"), None);
        assert_eq!(seal_state(&global, &file), SealState::Unsigned);
        assert!(seal_file(&global, &file).is_err());
        assert_eq!(
            fs::read_to_string(seal_path(&file)).expect("read"),
            format!("{}\n", sign(b"{}", ""))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_seal_failure_names_the_file_it_could_not_touch() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let file = temp.path().join("matrix.json");
        fs::write(&file, "{}").expect("write");
        signing_key(&global, true)
            .expect("key")
            .expect("a key was made");

        let seal = seal_path(&file);
        fs::write(&seal, "x").expect("seal");
        fs::set_permissions(&seal, fs::Permissions::from_mode(0o444)).expect("chmod");
        let error = seal_file(&global, &file).expect_err("read-only seal");
        fs::set_permissions(&seal, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(
            error
                .message
                .contains(seal.to_str().expect("seal path is utf8")),
            "{}",
            error.message
        );

        let unreadable = temp.path().join("other.json");
        fs::write(&unreadable, "{}").expect("write");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).expect("chmod");
        let error = seal_file(&global, &unreadable).expect_err("unreadable file");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(
            error
                .message
                .contains(unreadable.to_str().expect("file path is utf8")),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_stale_temporary_key_file_does_not_block_a_new_key() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::create_dir_all(&global).expect("global");
        let stale = global.join(format!("audit.key.{}", std::process::id()));
        fs::write(&stale, "stale").expect("stale");
        let key = signing_key(&global, true)
            .expect("key")
            .expect("a key was made");
        assert_eq!(key.len(), 64);
        assert_eq!(
            fs::read_to_string(key_file(&global)).expect("read").trim(),
            key
        );
    }

    #[test]
    fn a_key_that_cannot_be_saved_fails_with_the_message_that_says_so() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        fs::write(&global, "not a folder").expect("file");
        let error = signing_key(&global, true).expect_err("refused");
        assert!(
            error.message.contains("could not save its signing key"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("(EEXIST)"),
            "the OS error code, as upstream prints it: {}",
            error.message
        );
    }

    #[test]
    fn concurrent_key_creation_returns_the_key_that_is_saved() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global = temp.path().join("global");
        let keys: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    scope.spawn(|| {
                        signing_key(&global, true)
                            .expect("key")
                            .expect("a key was made")
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread"))
                .collect()
        });
        let saved = read_key(&global).expect("saved key");
        assert_eq!(saved.len(), 64);
        for key in keys {
            assert_eq!(key, saved);
        }
    }

    #[test]
    fn known_hmac_vector() {
        // RFC 4231 test case 2.
        assert_eq!(
            sign(b"what do ya want for nothing?", "Jefe"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
