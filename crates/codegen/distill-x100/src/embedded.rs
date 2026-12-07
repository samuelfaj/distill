// Modified for Distill by Samuel Fajreldines, 2026.
//! The pinned upstream skills and the Distill additions, compiled into the
//! binary, and their extraction to a folder the skill discovery scans.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/embedded_files.rs"));

/// The upstream release this build embeds.
pub const UPSTREAM_VERSION: &str = "0.1.6";
pub const UPSTREAM_COMMIT: &str = "c14a9a6d9400f3e09e4595332f3e416475c60837";

const REFERENCES: &str = "skills/100x/references/";
const ADDENDUM: &str = "distill/ADDENDUM.md";
const ADDENDUM_UNSLOP: &str = "distill/ADDENDUM-unslop.md";
const APPS: &str = "distill/apps.md";
const AGENTS: &str = "distill/agents/";
const VERSION_FILE: &str = ".distill-x100-version";

/// The bytes of an embedded file by its path, such as `skills/100x/SKILL.md`.
pub fn file(path: &str) -> Option<&'static [u8]> {
    FILES
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, bytes)| *bytes)
}

/// The text of an embedded file. Every embedded text file is UTF-8.
pub fn text(path: &str) -> Option<&'static str> {
    file(path).and_then(|bytes| std::str::from_utf8(bytes).ok())
}

/// The reference names `100x ref` lists: the files of the 100x skill's references folder.
pub fn references() -> Vec<String> {
    let mut names: Vec<String> = FILES
        .iter()
        .filter_map(|(name, _)| name.strip_prefix(REFERENCES)?.strip_suffix(".md"))
        .filter(|name| !name.contains('/'))
        .map(str::to_owned)
        .collect();
    names.sort();
    names
}

/// The text `100x ref <name>` prints. `apps` carries the Distill section after the upstream text.
pub fn reference(name: &str) -> Option<String> {
    let body = text(&format!("{REFERENCES}{name}.md"))?;
    if name == "apps" {
        return Some(format!(
            "{}\n{}",
            body.trim_end(),
            text(APPS).unwrap_or_default()
        ));
    }
    Some(body.to_owned())
}

/// Each extracted skill folder: its name, and the embedded prefix it comes from.
pub fn skill_sources() -> Vec<(String, String)> {
    let mut skills: Vec<(String, String)> = FILES
        .iter()
        .filter_map(|(name, _)| {
            let rest = name.strip_prefix("skills/")?;
            let (skill, file) = rest.split_once('/')?;
            (file == "SKILL.md").then(|| (skill.to_owned(), format!("skills/{skill}/")))
        })
        .collect();
    skills.push(("prove-it".to_owned(), "standalone/prove-it/".to_owned()));
    skills.push(("unslop-text".to_owned(), "vendor/unslop-text/".to_owned()));
    skills.sort();
    skills
}

/// A digest of every embedded file, so an extraction knows when it is stale.
pub fn content_hash() -> String {
    let mut hasher = Sha256::new();
    for (name, bytes) in FILES {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(bytes);
        hasher.update([0]);
    }
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A skill body as Distill ships it: the upstream `SKILL.md` with the Distill addendum after it.
pub fn skill_markdown(skill: &str, upstream: &str) -> String {
    let addendum = if skill == "unslop-text" {
        ADDENDUM_UNSLOP
    } else {
        ADDENDUM
    };
    format!(
        "{}\n{}",
        upstream.trim_end(),
        text(addendum).unwrap_or_default()
    )
}

/// The body of an embedded skill as a session states it: the Distill
/// `SKILL.md` without its frontmatter.
pub fn skill_body(skill: &str) -> Option<String> {
    let (_, prefix) = skill_sources()
        .into_iter()
        .find(|(name, _)| name == skill)?;
    let markdown = skill_markdown(skill, text(&format!("{prefix}SKILL.md"))?);
    let body = markdown
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(markdown.as_str(), |(_, body)| body);
    Some(body.trim_start().to_owned())
}

/// The agent definitions Distill ships with 100x, by file name.
pub fn agents() -> Vec<(&'static str, &'static [u8])> {
    FILES
        .iter()
        .filter_map(|(name, bytes)| Some((name.strip_prefix(AGENTS)?, *bytes)))
        .collect()
}

/// Extracts the skills and the agents. Returns the skills folder and the
/// agents folder, which skill and agent discovery scan.
pub fn extract(global: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
    let agents = global.join("agents");
    let mut first_error = fs::create_dir_all(&agents).err();
    if first_error.is_none() {
        for (name, bytes) in self::agents() {
            let target = agents.join(name);
            if fs::read(&target).ok().as_deref() != Some(bytes)
                && let Err(error) = write_atomic(&target, bytes)
            {
                first_error.get_or_insert(error);
            }
        }
    }
    // A failed agents write must not leave the skills out of date too.
    let skills = extract_skills(global);
    match first_error {
        Some(error) => Err(error),
        None => Ok((skills?, agents)),
    }
}

/// Writes a file through a temporary file in the same folder and renames it in,
/// so a concurrent reader sees the old file or the new one, never a partial one.
fn write_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp = target.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    if let Err(error) = fs::write(&temp, bytes) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    fs::rename(&temp, target).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Extracts every skill to `<global>/skills/<name>/` and returns that folder.
/// The folder is managed: it is rewritten whole when the embedded content
/// changes, so a local edit there does not survive an update. A skill of the
/// same name in a user skills folder takes precedence over it.
pub fn extract_skills(global: &Path) -> std::io::Result<PathBuf> {
    let dest = global.join("skills");
    let hash = content_hash();
    remove_stale_siblings(global);
    if marker_is(&dest, &hash) {
        return Ok(dest);
    }
    // A folder without the marker is not this tool's to delete.
    if dest.exists() && !dest.join(VERSION_FILE).is_file() {
        return Err(foreign_skills(&dest));
    }
    fs::create_dir_all(global)?;
    let staging = global.join(format!("skills.{}.tmp", std::process::id()));
    let old = global.join(format!("skills.{}.old", std::process::id()));
    // The standalone `100x` command's SIGINT, SIGTERM and SIGHUP handler runs
    // this cleanup, and so does its panic hook under `panic = "abort"`. A
    // SIGKILL, or a panic under `panic = "abort"` in a process that installed
    // no hook (the TUI, which extracts at startup), leaves the folders until
    // the next extraction removes a dead pid's.
    let cleanup = (staging.clone(), old.clone());
    let _cleanup = crate::signals::on_interrupt(move || {
        remove_path(&cleanup.0);
        remove_path(&cleanup.1);
    });
    remove_path(&staging);
    let _staging = Staging(staging.clone());
    write_staging(&staging, &hash)?;
    // A process in another PID namespace can share this staging name, so a
    // folder that looks alive may have been emptied or replaced. Verify every
    // expected file before renaming it in, or rebuild it, so a partial folder
    // never becomes a skills folder the next start refuses as not ours.
    steal_staged_file(&staging);
    if !staging_complete(&staging, &hash) {
        remove_path(&staging);
        write_staging(&staging, &hash)?;
        if !staging_complete(&staging, &hash) {
            return Err(std::io::Error::other(
                "the 100x skills staging folder was changed by another process",
            ));
        }
    }
    // Another process may have finished the same content while this one staged it.
    if marker_is(&dest, &hash) {
        return Ok(dest);
    }
    // Re-read the marker right before replacing: a folder that lost it is not this tool's to delete.
    if dest.exists() && !dest.join(VERSION_FILE).is_file() {
        return Err(foreign_skills(&dest));
    }
    // Rename the old folder aside and the new one in, then remove the old one,
    // so a crash never leaves a skills folder with entries but no marker, which
    // the next start would refuse as a folder 100x did not write.
    remove_path(&old);
    let mut had_dest = dest.exists();
    if had_dest {
        match move_dest_aside(&dest, &old, &hash)? {
            // Another process moved the folder aside and has not put its
            // content in yet, so there is nothing to move aside or restore.
            Aside::Vanished => had_dest = false,
            Aside::Moved => {}
            // Another process put the same content in place while this one staged it.
            Aside::ReplacedBySame => return Ok(dest),
        }
    }
    let renamed = if injected_replace_failure() {
        Err(std::io::Error::other("injected replace failure"))
    } else {
        fs::rename(&staging, &dest)
    };
    match renamed {
        Ok(()) => {
            if had_dest {
                remove_path(&old);
            }
            Ok(dest)
        }
        // Another process extracted the same content first.
        Err(_) if marker_is(&dest, &hash) => {
            if had_dest {
                remove_path(&old);
            }
            Ok(dest)
        }
        Err(error) => {
            if had_dest {
                let _ = fs::rename(&old, &dest);
            }
            Err(error)
        }
    }
}

/// Writes every embedded skill and the marker into a staging folder.
fn write_staging(staging: &Path, hash: &str) -> std::io::Result<()> {
    let mut written = 0usize;
    for (skill, prefix) in skill_sources() {
        for (name, bytes) in FILES
            .iter()
            .filter(|(name, _)| name.starts_with(prefix.as_str()))
        {
            let relative = &name[prefix.len()..];
            let target = staging.join(&skill).join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            if injected_failure(written) {
                return Err(std::io::Error::other("injected write failure"));
            }
            if relative == "SKILL.md" {
                let upstream = std::str::from_utf8(bytes).unwrap_or_default();
                fs::write(&target, skill_markdown(&skill, upstream))?;
            } else {
                fs::write(&target, bytes)?;
            }
            written += 1;
        }
    }
    fs::write(staging.join(VERSION_FILE), format!("{hash}\n"))
}

/// Whether a staging folder holds the marker and every expected embedded file.
fn staging_complete(staging: &Path, hash: &str) -> bool {
    marker_is(staging, hash)
        && skill_sources().into_iter().all(|(skill, prefix)| {
            FILES
                .iter()
                .filter(|(name, _)| name.starts_with(prefix.as_str()))
                .all(|(name, _)| {
                    let relative = &name[prefix.len()..];
                    staging.join(&skill).join(relative).is_file()
                })
        })
}

/// Test-only: removes one staged file once, playing a process in another PID
/// namespace that shares this staging folder.
fn steal_staged_file(staging: &Path) {
    #[cfg(test)]
    STEAL.with(|flag| {
        if flag.replace(false) {
            let _ = fs::remove_file(staging.join("100x").join("SKILL.md"));
        }
    });
    #[cfg(not(test))]
    let _ = staging;
}

/// Whether the folder carries the marker of exactly this embedded content.
fn marker_is(dest: &Path, hash: &str) -> bool {
    fs::read_to_string(dest.join(VERSION_FILE)).is_ok_and(|text| text.trim() == hash)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Aside {
    /// This process moved the stale folder aside.
    Moved,
    /// Another process put this content in place first, which is success.
    ReplacedBySame,
    /// Another process moved the stale folder aside and has not put its
    /// content in place yet.
    Vanished,
}

/// Renames the stale skills folder aside.
fn move_dest_aside(dest: &Path, old: &Path, hash: &str) -> std::io::Result<Aside> {
    race_step(dest, hash);
    match fs::rename(dest, old) {
        Ok(()) => Ok(Aside::Moved),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Another process moved the folder between `exists` and the rename.
            race_step(dest, hash);
            if marker_is(dest, hash) {
                return Ok(Aside::ReplacedBySame);
            }
            match fs::rename(dest, old) {
                Ok(()) => Ok(Aside::Moved),
                Err(_) if marker_is(dest, hash) => Ok(Aside::ReplacedBySame),
                Err(_) if !dest.exists() => Ok(Aside::Vanished),
                Err(_) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Test-only: plays the other process that replaces the skills folder between
/// the existence check and the rename.
fn race_step(dest: &Path, hash: &str) {
    #[cfg(test)]
    RACE.with(|state| match state.get() {
        1 => {
            remove_path(dest);
            state.set(2);
        }
        2 => {
            let _ = fs::create_dir_all(dest);
            let _ = fs::write(dest.join(VERSION_FILE), format!("{hash}\n"));
            state.set(0);
        }
        // The other process moved the folder aside and has not put its
        // content in place yet.
        4 => {
            remove_path(dest);
            state.set(5);
        }
        _ => {}
    });
    #[cfg(not(test))]
    let _ = (dest, hash);
}

/// A `skills` folder this tool did not write. Its message names the folder,
/// so the owner can move it aside and run again.
fn foreign_skills(dest: &Path) -> std::io::Error {
    std::io::Error::other(format!(
        "{} is a skills folder 100x did not write. 100x keeps its own skills there and rewrites them on update. \
         Move it aside with `mv {} {}.distill-backup` and run again.",
        dest.display(),
        dest.display(),
        dest.display()
    ))
}

/// Removes a folder or a file, whichever sits at `path`, ignoring a missing one.
fn remove_path(path: &Path) {
    if fs::symlink_metadata(path).is_err() {
        return;
    }
    let _ = fs::remove_dir_all(path).or_else(|_| fs::remove_file(path));
}

/// The pid in a `skills.<pid>.tmp` or `skills.<pid>.old` name.
fn stale_sibling_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("skills.")?;
    let pid = rest
        .strip_suffix(".tmp")
        .or_else(|| rest.strip_suffix(".old"))?;
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    pid.parse().ok()
}

/// Removes the staging and old folders a killed extraction left behind.
/// A folder of a running process is kept, so two extractions can overlap.
fn remove_stale_siblings(global: &Path) {
    let Ok(entries) = fs::read_dir(global) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(stale_sibling_pid) else {
            continue;
        };
        if pid != std::process::id() && !crate::proc::process_alive(pid) {
            remove_path(&entry.path());
        }
    }
}

/// Removes the staging folder when extraction returns early. A signal or a
/// panic under `panic = "abort"` does not return, so `on_interrupt` handles
/// those.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        remove_path(&self.0);
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER_WRITES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static FAIL_REPLACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RACE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static STEAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test-only: fails the extraction once `written` files are on disk.
fn injected_failure(written: usize) -> bool {
    #[cfg(test)]
    {
        FAIL_AFTER_WRITES.with(|after| after.get().is_some_and(|after| written >= after))
    }
    #[cfg(not(test))]
    {
        let _ = written;
        false
    }
}

/// Test-only: fails the rename that puts the new skills folder in place.
fn injected_replace_failure() -> bool {
    #[cfg(test)]
    {
        FAIL_REPLACE.with(|flag| flag.get())
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agents_error_still_extracts_the_skills() {
        let temp = tempfile::tempdir().expect("temp");
        let global = temp.path();
        fs::write(global.join("agents"), "not a folder").expect("write");
        assert!(extract(global).is_err());
        assert!(global.join("skills").join(VERSION_FILE).is_file());
    }

    #[test]
    fn embeds_every_upstream_skill_and_reference() {
        let names: Vec<String> = skill_sources().into_iter().map(|(name, _)| name).collect();
        for skill in [
            "100x",
            "100x-adhd",
            "100x-bakeoff",
            "100x-continue",
            "100x-grind",
            "100x-judge",
            "100x-mockup",
            "100x-overnight",
            "100x-report",
            "100x-setup",
            "100x-solo",
            "100x-status",
            "100x-wrapup",
            "prove-it",
            "unslop-text",
        ] {
            assert!(
                names.iter().any(|name| name == skill),
                "missing skill {skill}"
            );
        }
        assert!(references().iter().any(|name| name == "properties"));
        assert!(reference("apps").is_some_and(|text| text.contains("## Distill")));
        assert!(file("skills/100x/assets/property-checker.mjs").is_some());
    }

    #[test]
    fn a_skills_folder_this_tool_did_not_write_is_left_alone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mine = temp.path().join("skills/mine/SKILL.md");
        fs::create_dir_all(mine.parent().expect("parent")).expect("dir");
        fs::write(&mine, "my own skill\n").expect("mine");
        let error = extract_skills(temp.path()).expect_err("refused");
        assert!(
            error
                .to_string()
                .contains(&temp.path().join("skills").display().to_string()),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&mine).expect("read"), "my own skill\n");
        assert!(!temp.path().join("skills").join(VERSION_FILE).exists());
    }

    #[test]
    fn a_stale_marked_folder_is_replaced() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dest = temp.path().join("skills");
        fs::create_dir_all(dest.join("old")).expect("old");
        fs::write(dest.join(VERSION_FILE), "stale\n").expect("marker");
        let extracted = extract_skills(temp.path()).expect("extract");
        assert!(extracted.join("100x/SKILL.md").is_file());
        assert!(!dest.join("old").exists());
        assert!(
            !temp
                .path()
                .join(format!("skills.{}.old", std::process::id()))
                .exists()
        );
        assert_eq!(
            fs::read_to_string(dest.join(VERSION_FILE))
                .expect("marker")
                .trim(),
            content_hash()
        );
    }

    #[test]
    fn another_process_finishing_first_is_not_a_failed_replace() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dest = temp.path().join("skills");
        let old = temp.path().join("skills.old");
        fs::create_dir_all(dest.join("old")).expect("old");
        fs::write(dest.join(VERSION_FILE), "stale\n").expect("marker");
        let hash = content_hash();
        RACE.with(|state| state.set(1));
        let aside = move_dest_aside(&dest, &old, &hash).expect("no error");
        assert_eq!(
            aside,
            Aside::ReplacedBySame,
            "another process finished the replace"
        );
        assert_eq!(
            fs::read_to_string(dest.join(VERSION_FILE))
                .expect("marker")
                .trim(),
            hash
        );
        assert!(!old.exists());
    }

    #[test]
    fn a_folder_another_process_moved_aside_is_not_a_failed_replace() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dest = temp.path().join("skills");
        fs::create_dir_all(dest.join("old")).expect("old");
        fs::write(dest.join(VERSION_FILE), "stale\n").expect("marker");
        // The other process moves the folder aside and has not renamed its
        // staging folder in when this one looks twice.
        RACE.with(|state| state.set(4));
        let extracted = extract_skills(temp.path()).expect("extract");
        assert!(extracted.join("100x/SKILL.md").is_file());
        assert_eq!(
            fs::read_to_string(dest.join(VERSION_FILE))
                .expect("marker")
                .trim(),
            content_hash()
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_agent_write_replaces_the_file_not_what_a_symlink_points_to() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().expect("tempdir");
        let agents = temp.path().join("agents");
        fs::create_dir_all(&agents).expect("agents");
        let outside = temp.path().join("outside.md");
        fs::write(&outside, "outside\n").expect("outside");
        let target = agents.join("x100-judge.md");
        symlink(&outside, &target).expect("symlink");
        extract(temp.path()).expect("extract");
        assert!(
            !fs::symlink_metadata(&target)
                .expect("meta")
                .file_type()
                .is_symlink(),
            "the agent file is replaced, not written through"
        );
        assert_eq!(fs::read_to_string(&outside).expect("read"), "outside\n");
    }

    #[test]
    fn a_refused_skills_folder_still_leaves_the_agents_extracted() {
        let temp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(temp.path().join("skills/mine")).expect("foreign skills");
        assert!(
            extract(temp.path()).is_err(),
            "the foreign folder is refused"
        );
        assert!(
            temp.path().join("agents/x100-judge.md").is_file(),
            "agents are written even when the skills folder is refused"
        );
    }

    #[test]
    fn extraction_removes_leftovers_of_dead_processes_even_when_up_to_date() {
        let temp = tempfile::tempdir().expect("tempdir");
        extract_skills(temp.path()).expect("extract");
        // A pid no process can have, so the folders count as a killed run's.
        let dead = u32::MAX;
        assert!(!crate::proc::process_alive(dead));
        let mut stale = Vec::new();
        for suffix in ["tmp", "old"] {
            let folder = temp.path().join(format!("skills.{dead}.{suffix}"));
            fs::create_dir_all(folder.join("leftover")).expect("leftover");
            fs::write(folder.join("leftover/file"), "x").expect("file");
            stale.push(folder);
        }
        extract_skills(temp.path()).expect("extract again");
        for folder in &stale {
            assert!(!folder.exists(), "{} left behind", folder.display());
        }
    }

    #[test]
    fn leftover_cleanup_leaves_a_live_processes_folder_alone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let live = temp
            .path()
            .join(format!("skills.{}.old", std::process::id()));
        fs::create_dir_all(&live).expect("live");
        remove_stale_siblings(temp.path());
        assert!(live.exists(), "a running extraction keeps its folder");
        remove_path(&live);
    }

    #[test]
    fn only_tmp_and_old_folders_with_a_numeric_pid_are_leftovers() {
        assert_eq!(stale_sibling_pid("skills.123.tmp"), Some(123));
        assert_eq!(stale_sibling_pid("skills.123.old"), Some(123));
        assert_eq!(stale_sibling_pid("skills"), None);
        assert_eq!(stale_sibling_pid("skills.tmp"), None);
        assert_eq!(stale_sibling_pid("skills.x.tmp"), None);
        assert_eq!(stale_sibling_pid("skills.123.old.bak"), None);
    }

    #[test]
    fn a_replace_that_cannot_finish_puts_the_old_skills_back() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dest = temp.path().join("skills");
        fs::create_dir_all(dest.join("old")).expect("old");
        fs::write(dest.join(VERSION_FILE), "stale\n").expect("marker");
        FAIL_REPLACE.with(|flag| flag.set(true));
        let result = extract_skills(temp.path());
        FAIL_REPLACE.with(|flag| flag.set(false));
        assert!(result.is_err(), "the failed replace reports the error");
        assert!(
            dest.join("old").is_dir(),
            "the old skills folder is back in place"
        );
        assert_eq!(
            fs::read_to_string(dest.join(VERSION_FILE)).expect("marker"),
            "stale\n"
        );
        assert!(
            !temp
                .path()
                .join(format!("skills.{}.old", std::process::id()))
                .exists()
        );
    }

    #[test]
    fn a_failed_extraction_leaves_no_staging_folder() {
        let temp = tempfile::tempdir().expect("tempdir");
        FAIL_AFTER_WRITES.with(|after| after.set(Some(1)));
        let result = extract_skills(temp.path());
        FAIL_AFTER_WRITES.with(|after| after.set(None));
        assert!(result.is_err());
        let staging = temp
            .path()
            .join(format!("skills.{}.tmp", std::process::id()));
        assert!(!staging.exists(), "{} left behind", staging.display());
    }

    #[test]
    fn a_staging_folder_that_lost_a_file_is_rebuilt_before_it_is_renamed_in() {
        let temp = tempfile::tempdir().expect("tempdir");
        STEAL.with(|flag| flag.set(true));
        let dir = extract_skills(temp.path()).expect("extract");
        assert!(dir.join("100x/SKILL.md").is_file());
        assert!(marker_is(&dir, &content_hash()));
    }

    #[test]
    fn extraction_appends_the_addendum_and_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = extract_skills(temp.path()).expect("extract");
        let body = fs::read_to_string(dir.join("100x/SKILL.md")).expect("skill");
        assert!(body.starts_with("---\nname: 100x\n"));
        assert!(body.contains("## In Distill"));
        let unslop = fs::read_to_string(dir.join("unslop-text/SKILL.md")).expect("unslop");
        assert!(unslop.contains("`100x text`"));
        assert!(dir.join("100x/references/core.md").is_file());
        assert!(dir.join("prove-it/SKILL.md").is_file());
        let body = skill_body("100x").expect("body");
        assert!(
            body.starts_with("# 100x"),
            "frontmatter stripped: {}",
            &body[..40]
        );
        let (_, agents) = extract(temp.path()).expect("extract all");
        assert!(agents.join("x100-judge.md").is_file());
        fs::write(dir.join("100x/extra.txt"), "x").expect("write");
        extract_skills(temp.path()).expect("again");
        assert!(
            dir.join("100x/extra.txt").exists(),
            "an unchanged version is not rewritten"
        );
    }
}
