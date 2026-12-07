// Modified for Distill by Samuel Fajreldines, 2026.
//! Small git calls. Like the upstream tool, 100x assumes `git` is on PATH.

use std::path::Path;
use std::process::{Command, Stdio};

/// Runs `git -C <root> <args>` and returns its trimmed stdout when it exits 0.
pub fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The short hash of HEAD, or `no-commit` before the first commit.
pub fn head_short(root: &Path) -> String {
    git(root, &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "no-commit".to_owned())
}

/// The lines of `git <args>` output, without empty lines.
pub fn lines(root: &Path, args: &[&str]) -> Vec<String> {
    git(root, args)
        .map(|text| {
            text.lines()
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
