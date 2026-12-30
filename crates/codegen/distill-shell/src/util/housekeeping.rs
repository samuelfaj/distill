//! Housekeeping that reads the whole distill home runs on a schedule shared by every process, not at each start.

use std::fs::{OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

pub(crate) const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Whether the caller should run `job` now. A yes also claims the next `every` across the processes sharing `home`.
/// The claim lands before the job runs, so one that is killed waits its turn instead of costing every start another scan.
pub(crate) fn claim(home: &Path, job: &str, every: Duration) -> bool {
    // Unit tests open sessions in the home of whoever runs them, which is not theirs to clean
    if cfg!(test) && home == distill_config::distill_home() {
        return false;
    }
    try_claim(&home.join("housekeeping").join(job), every).unwrap_or_else(|error| {
        tracing::debug!(job, %error, "housekeeping stamp is unusable; skipping the job");
        false
    })
}

fn try_claim(stamp: &Path, every: Duration) -> std::io::Result<bool> {
    if let Some(dir) = stamp.parent() {
        distill_config::create_dir_all_owner_only(dir)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(stamp)?;
    // A home whose filesystem has no locks still gets its housekeeping; at worst two processes both do it
    if matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
        return Ok(false);
    }
    let metadata = file.metadata()?;
    // An empty stamp is the one just created above. A stamp from the future is a clock that moved back, not a recent run
    let claimed = metadata.len() > 0 && metadata.modified()?.elapsed().is_ok_and(|age| age < every);
    if claimed {
        return Ok(false);
    }
    file.write_all(b"claimed\n")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn set_stamp(home: &Path, job: &str, at: SystemTime) {
        OpenOptions::new()
            .write(true)
            .open(home.join("housekeeping").join(job))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    /// Every conversation is its own process, so a scan gated per process still runs once per conversation opened.
    #[test]
    fn a_job_runs_once_per_interval_whoever_asks() {
        let home = tempfile::tempdir().unwrap();
        assert!(claim(home.path(), "scan", DAY));
        assert!(!claim(home.path(), "scan", DAY));
        assert!(
            claim(home.path(), "other", DAY),
            "jobs do not share a claim"
        );

        let yesterday = SystemTime::now() - DAY - Duration::from_secs(1);
        set_stamp(home.path(), "scan", yesterday);
        assert!(!claim(home.path(), "scan", 2 * DAY));
        assert!(claim(home.path(), "scan", DAY));
        assert!(!claim(home.path(), "scan", DAY));
    }

    /// Tests open sessions in the default home, and the housekeeping of an unreleased version is not something to try on real data.
    #[test]
    fn a_unit_test_never_cleans_the_home_of_whoever_runs_it() {
        assert!(!claim(&distill_config::distill_home(), "scan", DAY));
    }

    /// A stamp ahead of the clock would otherwise switch the housekeeping off until the clock catches up.
    #[test]
    fn a_clock_that_moved_back_does_not_stop_the_job() {
        let home = tempfile::tempdir().unwrap();
        assert!(claim(home.path(), "scan", DAY));
        set_stamp(home.path(), "scan", SystemTime::now() + 30 * DAY);
        assert!(claim(home.path(), "scan", DAY));
    }
}
