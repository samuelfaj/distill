// Modified for Distill by Samuel Fajreldines, 2026.
//! The 100x engineering pipeline for Distill.
//!
//! The pinned upstream skills (`upstream/`) are embedded in the binary and
//! extracted for skill discovery ([`embedded`]). The `100x` command the skills
//! call is implemented here in Rust ([`cli`]), so a run needs no Node. The
//! harness reads the same files the command writes (the proof ledger, the run
//! folder `.100x/`) through the public modules.

use std::io::Write;
use std::path::PathBuf;

pub mod args;
pub mod cli;
pub mod config;
pub mod doctor;
pub mod embedded;
pub mod eval;
pub mod finish;
pub mod gallery;
pub mod git;
pub mod harness;
pub mod jsonfile;
pub mod night;
pub mod paths;
pub mod proc;
pub mod project;
pub mod review;
pub mod runlog;
pub mod seal;
pub mod shots;
pub mod signals;
pub mod solo;
pub mod state;
pub mod text;
pub mod tsv;
pub mod validate;
pub mod verify;
pub mod words;

/// A failure a command reports: the message goes to stderr and the command
/// exits with `code`, as the upstream `CliError` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    pub code: i32,
    pub message: String,
}

impl Fail {
    pub fn new(message: impl Into<String>) -> Self {
        Self::code(1, message)
    }

    pub fn code(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl Fail {
    /// A file operation failure that names the file, as upstream's fs errors do.
    pub fn at(path: &std::path::Path, error: std::io::Error) -> Self {
        Self::new(plain_message(error.kind(), Some(path), &error))
    }
}

fn plain_message(
    kind: std::io::ErrorKind,
    path: Option<&std::path::Path>,
    error: &std::io::Error,
) -> String {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            let target = path.map_or_else(|| "here".to_owned(), |path| path.display().to_string());
            format!(
                "cannot write {target}. It is read-only for you. Work in a folder you can write to, or change who may write there."
            )
        }
        ErrorKind::StorageFull => {
            "the disk is full, so nothing can be saved. Free some space and run it again."
                .to_owned()
        }
        _ => error.to_string(),
    }
}

impl From<std::io::Error> for Fail {
    fn from(error: std::io::Error) -> Self {
        Self::new(plain_message(error.kind(), None, &error))
    }
}

/// What a command returns: its exit code, or a failure to report.
pub type CmdResult = Result<i32, Fail>;

/// Where a command runs and where it writes. Tests build one over buffers and
/// temporary folders, so no command reads the process cwd or environment for
/// these.
pub struct Ctx<'a> {
    pub cwd: PathBuf,
    /// The global 100x folder (`$X100_HOME`, else `<distill home>/x100`).
    pub global: PathBuf,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

impl Ctx<'_> {
    /// Writes one line to stdout. A closed pipe is not an error worth a failure.
    pub fn say(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.out, "{}", text.as_ref());
    }

    /// Writes text to stdout as is.
    pub fn print(&mut self, text: impl AsRef<str>) {
        let _ = write!(self.out, "{}", text.as_ref());
    }

    /// Writes one line to stderr.
    pub fn warn(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.err, "{}", text.as_ref());
    }
}
