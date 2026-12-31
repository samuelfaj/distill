// Modified for Distill by Samuel Fajreldines, 2026.
//! Deletes the stored outputs that no conversation can get back to.
//!
//! A conversation gets to an output by its file name, which is in its text, in its output index, in the memory it is given, or in another output it can get to.
//! The owners recorded next to an output are not enough: a name also travels in a subagent's report, a fork or a pasted message.
//! So this reads everything the conversations and memories in the home consist of, and deletes nothing when a part of that cannot be read.
//! A path noted anywhere else, such as in a file of a project, does not keep an output.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::bytes::Regex;
use walkdir::WalkDir;

use super::{ownership_dir, sha256};
use crate::session::persistence::{is_stale, resolve_cleanup_ttl_days};
use crate::util::housekeeping;

/// Any case, because a filesystem may not tell them apart.
static NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)[0-9a-f]{16}\.txt").expect("the pattern is valid"));
const NAME_BYTES: usize = "0123456789abcdef.txt".len();
const READ_BYTES: u64 = 1024 * 1024;

/// Deletes the unreachable outputs older than `storage.cleanup_ttl_days`, once per that many days.
/// Reading every conversation takes minutes when there are tens of thousands, so call it from a process that has lasted a while.
pub(crate) fn remove_unreachable_outputs() {
    const JOB: &str = "unreachable-outputs";
    let home = crate::util::distill_home::distill_home();
    let ttl_days = resolve_cleanup_ttl_days();
    let Some(claim) = housekeeping::claim(&home, JOB, housekeeping::DAY * ttl_days) else {
        return;
    };
    let _release = crate::heap_profile::ReleaseWhenIdle;
    match remove_unreachable_in(&home, ttl_days) {
        Ok(removed) => tracing::info!(removed, "deleted the stored outputs out of reach"),
        Err(error) => {
            tracing::warn!(%error, "kept all stored outputs: not every conversation could be read");
        }
    }
    claim.done();
}

fn remove_unreachable_in(home: &Path, ttl_days: u32) -> io::Result<usize> {
    // Some filesystems keep whole seconds
    let started = SystemTime::now() - Duration::from_secs(2);
    let store = home.join("jev").join("store");
    let path = |output: u64| store.join(file_name(output));
    if !outputs(&store).any(|output| is_old(&path(output), ttl_days)) {
        return Ok(0);
    }

    let mut reachable = Reachable::default();
    let mut orphans = Vec::new();
    // The second round reads what was written or moved here while the first one ran.
    // Windows does not say when a file was moved, so there it reads everything again
    for since in [None, Some(started).filter(|_| cfg!(unix))] {
        reachable.read_files(WalkDir::new(home.join("sessions")).min_depth(2), since)?;
        for memory in ["memory", "memory-v2", "agent-memory"].map(|name| home.join(name)) {
            match memory.symlink_metadata() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                _ => reachable.read_files(WalkDir::new(memory), since)?,
            }
        }
        orphans = reachable.read_indexes(&home.join("jev").join("output-manifests"), ttl_days)?;
        reachable.read_outputs(&store)?;
    }

    for index in orphans {
        let _ = std::fs::remove_file(index);
    }
    let expired: Vec<u64> = outputs(&store)
        .filter(|output| !reachable.outputs.contains(output) && is_old(&path(*output), ttl_days))
        .collect();
    let mut removed = 0;
    for output in expired {
        removed += usize::from(remove_if_old(&path(output), ttl_days).unwrap_or(false));
    }
    Ok(removed)
}

/// Deletes an output unless it was stored again since. Whoever does that now waits for the lock, finds it gone and writes it anew.
fn remove_if_old(path: &Path, ttl_days: u32) -> io::Result<bool> {
    let file = File::open(path)?;
    if file.try_lock().is_err() || !is_stale(file.metadata()?.modified()?, ttl_days) {
        return Ok(false);
    }
    // First, because the next one to store it records itself as an owner
    if let Ok(owners) = ownership_dir(path) {
        let _ = std::fs::remove_dir_all(owners);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

#[derive(Default)]
struct Reachable {
    /// Hashed ids, which is how an output index names its conversation.
    conversations: HashSet<String>,
    outputs: HashSet<u64>,
    /// Those of `outputs` that were not searched for further names yet.
    unread: Vec<u64>,
    /// One buffer for all files.
    text: Vec<u8>,
}

impl Reachable {
    /// With `since`, reads only what was written or moved here after that, and the conversations it has not seen before.
    fn read_files(&mut self, folder: WalkDir, since: Option<SystemTime>) -> io::Result<()> {
        let mut since_here = since;
        // A conversation that was moved to another disk and linked from here still counts
        for entry in folder.follow_links(true) {
            let entry = match entry {
                Err(error) if error.depth() > 0 && is_deleted(&error) => continue,
                entry => entry?,
            };
            if entry.file_type().is_dir() {
                let id = sha256(entry.file_name().as_encoded_bytes());
                let is_new = self.conversations.insert(id);
                if entry.depth() == 2 {
                    since_here = since.filter(|_| !is_new);
                }
            } else if entry.file_type().is_file() && !is_lock(entry.path()) {
                self.read(entry.path(), since_here)?;
            }
        }
        Ok(())
    }

    /// Returns the old indexes whose conversation is gone.
    fn read_indexes(&mut self, indexes: &Path, ttl_days: u32) -> io::Result<Vec<PathBuf>> {
        let mut orphans = Vec::new();
        let entries = match std::fs::read_dir(indexes) {
            Err(error) if is_gone(&error, indexes) => return Ok(orphans),
            entries => entries?,
        };
        for index in entries {
            let index = index?.path();
            let id = index.file_stem().and_then(OsStr::to_str);
            if id.is_some_and(|id| self.conversations.contains(id)) || !is_old(&index, ttl_days) {
                self.read(&index, None)?;
            } else {
                orphans.push(index);
            }
        }
        Ok(orphans)
    }

    /// An output can name others: a report that was cut short says where the whole one is.
    fn read_outputs(&mut self, store: &Path) -> io::Result<()> {
        while let Some(output) = self.unread.pop() {
            self.read(&store.join(file_name(output)), None)?;
        }
        Ok(())
    }

    /// Notes the outputs named in the file at `path`; with `since`, only if it was written or moved here after that.
    fn read(&mut self, path: &Path, since: Option<SystemTime>) -> io::Result<()> {
        match self.try_read(path, since) {
            Err(error) if is_gone(&error, path) => Ok(()),
            result => result,
        }
    }

    fn try_read(&mut self, path: &Path, since: Option<SystemTime>) -> io::Result<()> {
        if let Some(since) = since
            && changed_at(&std::fs::metadata(path)?)? < since
        {
            return Ok(());
        }
        let mut file = File::open(path)?;
        self.text.clear();
        loop {
            let read = file.by_ref().take(READ_BYTES).read_to_end(&mut self.text)?;
            for name in NAME.find_iter(&self.text) {
                if let Some(output) = std::str::from_utf8(name.as_bytes())
                    .ok()
                    .and_then(parse_name)
                    && self.outputs.insert(output)
                {
                    self.unread.push(output);
                }
            }
            if (read as u64) < READ_BYTES {
                return Ok(());
            }
            // The rest of a name may come with the next read
            self.text.drain(..self.text.len() - (NAME_BYTES - 1));
        }
    }
}

fn file_name(output: u64) -> String {
    format!("{output:016x}.txt")
}

fn parse_name(name: &str) -> Option<u64> {
    let output = u64::from_str_radix(name.get(..16)?, 16).ok()?;
    file_name(output)
        .eq_ignore_ascii_case(name)
        .then_some(output)
}

/// The outputs in the store; none when it cannot be listed.
fn outputs(store: &Path) -> impl Iterator<Item = u64> {
    let entries = std::fs::read_dir(store).into_iter().flatten().flatten();
    entries.filter_map(|entry| parse_name(entry.file_name().to_str()?))
}

fn is_old(path: &Path, ttl_days: u32) -> bool {
    std::fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| is_stale(modified, ttl_days))
}

/// When a file got its text or its place, whichever is later: one that is moved here keeps the date of its text.
fn changed_at(metadata: &Metadata) -> io::Result<SystemTime> {
    let written = metadata.modified()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let seconds = u64::try_from(metadata.ctime()).unwrap_or(0);
        let placed = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds + 1));
        Ok(placed.map_or(written, |placed| placed.max(written)))
    }
    #[cfg(not(unix))]
    Ok(written)
}

fn is_deleted(error: &walkdir::Error) -> bool {
    let cause = error.io_error().zip(error.path());
    cause.is_some_and(|(error, path)| is_gone(error, path))
}

/// Lock files and the shared memory of SQLite hold no text, and Windows lets nobody read them while they are in use.
fn is_lock(path: &Path) -> bool {
    let extension = path.extension().and_then(OsStr::to_str);
    matches!(extension, Some("lock" | "sqlite-shm"))
}

/// Whether reading `path` failed because it was deleted meanwhile, and not because it is a link that leads nowhere.
fn is_gone(error: &io::Error, path: &Path) -> bool {
    error.kind() == io::ErrorKind::NotFound && !path.is_symlink()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use filetime::FileTime;
    use tempfile::TempDir;

    use super::super::{SessionOutput, manifest_path, register_session_output, store_payload_in};
    use super::*;

    const TTL_DAYS: u32 = 30;

    fn make_old(path: &Path) {
        let then = SystemTime::now() - 40 * housekeeping::DAY;
        filetime::set_file_mtime(path, FileTime::from_system_time(then)).unwrap();
    }

    struct Home(TempDir);

    impl Home {
        fn new() -> Self {
            let home = Self(TempDir::new().unwrap());
            std::fs::create_dir(home.path("sessions")).unwrap();
            home
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.0.path().join(relative)
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.path(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn old_output(&self, text: &str) -> PathBuf {
            let path = store_payload_in(&self.path("jev/store"), text).unwrap();
            make_old(&path);
            path
        }

        fn old_index(&self, conversation: &str, output: &Path) -> PathBuf {
            let index = manifest_path(&self.path("jev"), conversation);
            let entry = SessionOutput {
                session_id: conversation.to_owned(),
                tool: "grep".to_owned(),
                call_id: "call".to_owned(),
                is_error: false,
                status: None,
                path: output.to_owned(),
            };
            register_session_output(&index, &entry).unwrap();
            make_old(&index);
            index
        }

        fn clean(&self) -> io::Result<usize> {
            remove_unreachable_in(self.0.path(), TTL_DAYS)
        }
    }

    /// Losing one is silent: the model is sent to a file that is not there.
    #[test]
    fn an_output_stays_while_a_conversation_can_get_to_it() {
        let home = Home::new();
        let named = home.old_output("named in the history");
        let in_checkpoint = home.old_output("back in the history after a rewind");
        let indexed = home.old_output("found by a search");
        let whole = home.old_output("a whole report");
        let cut = home.old_output(&format!("a report, whole at {}", whole.display()));
        let remembered = home.old_output("noted for later conversations");
        let pasted = home.old_output("typed by hand");
        let orphan = home.old_output("of a deleted conversation");
        let recent = store_payload_in(&home.path("jev/store"), "not in any text yet").unwrap();

        home.write(
            "sessions/cwd/one/chat_history.jsonl",
            &named.display().to_string(),
        );
        home.write(
            "sessions/cwd/one/compaction_checkpoints/1.json",
            &in_checkpoint.display().to_string(),
        );
        home.write(
            "memory-v2/global/notes.md",
            &remembered.display().to_string(),
        );
        let name = pasted.file_name().unwrap().to_str().unwrap();
        home.write("sessions/cwd/prompt_history.jsonl", &name.to_uppercase());
        home.write("sessions/cwd/two/summary.json", "{}");
        let index = home.old_index("two", &indexed);
        home.old_index("two", &cut);
        let orphan_index = home.old_index("deleted", &orphan);
        let orphan_owners = ownership_dir(&orphan).unwrap();
        assert!(orphan_owners.is_dir());

        assert_eq!(home.clean().unwrap(), 1);
        for kept in [
            &named,
            &in_checkpoint,
            &indexed,
            &cut,
            &whole,
            &recent,
            &index,
            &remembered,
            &pasted,
        ] {
            assert!(kept.is_file(), "{} must stay", kept.display());
        }
        for gone in [&orphan, &orphan_index, &orphan_owners] {
            assert!(!gone.exists(), "{} must go", gone.display());
        }

        std::fs::remove_dir_all(home.path("sessions/cwd/two")).unwrap();
        assert_eq!(home.clean().unwrap(), 3);
        assert!(
            [&named, &in_checkpoint, &remembered, &pasted]
                .iter()
                .all(|kept| kept.is_file())
        );
        assert!(!indexed.exists() && !cut.exists() && !whole.exists() && !index.exists());
    }

    /// An unplugged disk or a file of another user hides what a conversation needs.
    #[test]
    fn nothing_goes_when_a_conversation_cannot_be_read() {
        let home = Home::new();
        let output = home.old_output("perhaps of the hidden conversation");
        #[cfg(unix)]
        {
            home.write("sessions/cwd/one/chat_history.jsonl", "nothing");
            for link in [
                "sessions/elsewhere",
                "sessions/cwd/two",
                "sessions/cwd/one/a.jsonl",
                "memory",
            ] {
                std::os::unix::fs::symlink("/nonexistent/disk", home.path(link)).unwrap();
                assert!(home.clean().is_err(), "{link} leads nowhere");
                assert!(output.is_file());
                std::fs::remove_file(home.path(link)).unwrap();
            }
        }
        std::fs::remove_dir_all(home.path("sessions")).unwrap();
        assert!(home.clean().is_err());
        assert!(output.is_file());

        // With everything there, the same output goes
        std::fs::create_dir(home.path("sessions")).unwrap();
        assert_eq!(home.clean().unwrap(), 1);
    }

    #[test]
    fn a_name_that_two_reads_share_is_found() {
        let home = Home::new();
        let output = home.old_output("named across the edge");
        let name = output.file_name().unwrap().to_str().unwrap();
        for before in 0..=NAME_BYTES {
            let padding = "x".repeat(READ_BYTES as usize - before);
            home.write(
                "sessions/cwd/one/updates.jsonl",
                &format!("{padding}{name} and more"),
            );
            assert_eq!(home.clean().unwrap(), 0, "{before} bytes in the first read");
        }
    }

    /// Reading takes minutes, and meanwhile somebody may paste the path of an old output or put a conversation back from a backup.
    #[test]
    fn what_appears_during_the_first_round_counts() {
        let home = Home::new();
        let output = home.old_output("pasted later");
        let restored = home.old_output("named in a backup");
        home.write("sessions/cwd/one/chat_history.jsonl", "nothing yet");
        make_old(&home.path("sessions/cwd/one/chat_history.jsonl"));
        let started = SystemTime::now() - Duration::from_secs(2);

        let mut reachable = Reachable::default();
        let sessions = || WalkDir::new(home.path("sessions")).min_depth(2);
        reachable.read_files(sessions(), None).unwrap();
        reachable.read_files(sessions(), Some(started)).unwrap();
        assert!(reachable.outputs.is_empty());
        home.write(
            "sessions/cwd/one/chat_history.jsonl",
            &output.display().to_string(),
        );
        reachable.read_files(sessions(), Some(started)).unwrap();
        assert_eq!(reachable.outputs.len(), 1);

        let history = "sessions/cwd/two/chat_history.jsonl";
        home.write(history, &restored.display().to_string());
        make_old(&home.path(history));
        reachable.read_files(sessions(), Some(started)).unwrap();
        assert_eq!(reachable.outputs.len(), 2);
    }

    /// The report on a goal is written elsewhere and moved into the conversation when the goal ends.
    #[cfg(unix)]
    #[test]
    fn an_old_file_that_is_moved_here_during_the_first_round_counts() {
        let home = Home::new();
        let output = home.old_output("named in a report");
        home.write("sessions/cwd/one/chat_history.jsonl", "nothing");
        home.write("scratch/report.md", &output.display().to_string());
        let report = home.path("scratch/report.md");
        make_old(&report);
        std::thread::sleep(Duration::from_millis(1500));
        let started = SystemTime::now() - Duration::from_millis(100);
        assert!(changed_at(&report.metadata().unwrap()).unwrap() < started);

        let mut reachable = Reachable::default();
        let sessions = || WalkDir::new(home.path("sessions")).min_depth(2);
        reachable.read_files(sessions(), None).unwrap();
        std::fs::rename(report, home.path("sessions/cwd/one/report.md")).unwrap();
        reachable.read_files(sessions(), Some(started)).unwrap();
        assert_eq!(reachable.outputs.len(), 1);
    }
}
