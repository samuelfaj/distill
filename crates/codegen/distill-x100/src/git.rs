// Modified for Distill by Samuel Fajreldines, 2026.
//! Small git calls. Like the upstream tool, 100x assumes `git` is on PATH.

use std::path::Path;
use std::process::{Command, Output, Stdio};

/// Runs `git -C <root> <args>` and returns its stdout when it exits 0.
fn run(root: &Path, args: &[&str]) -> Option<Output> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output)
}

/// Runs `git -C <root> <args>` and returns its trimmed stdout when it exits 0.
pub fn git(root: &Path, args: &[&str]) -> Option<String> {
    run(root, args).map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Like `git`, but keeps stdout as it came. A `-z` list is NUL-separated, and
/// trimming would eat a leading space in the first file name.
pub fn git_raw(root: &Path, args: &[&str]) -> Option<String> {
    run(root, args).map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_separated_list_keeps_a_name_with_a_leading_space() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path();
        assert!(git(root, &["init", "-q"]).is_some(), "git init");
        let name = " leading name.mjs";
        std::fs::write(root.join(name), "x\n").expect("write");
        assert!(git(root, &["add", "--", name]).is_some(), "git add");
        let raw = git_raw(root, &["ls-files", "-z"]).expect("lists");
        assert_eq!(raw, format!("{name}\0"), "{raw:?}");
        assert_eq!(
            git(root, &["ls-files", "-z"]),
            Some(format!("{name}\0").trim().to_owned())
        );
    }
}
