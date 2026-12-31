//! Housekeeping that reads the whole distill home runs on a schedule shared by every process, not at each start.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read as _, Seek as _, Write as _};
use std::path::Path;
use std::time::Duration;

pub(crate) const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What a stamp says once its job reached the end.
const DONE: &str = "done\n";

/// The right to run a job, which nobody else gets while this lives.
pub(crate) struct Claim(File);

impl Claim {
    /// The job reached its end, so its whole interval starts now.
    pub(crate) fn done(mut self) {
        let written = self
            .0
            .rewind()
            .and_then(|()| self.0.write_all(DONE.as_bytes()))
            .and_then(|()| self.0.set_len(DONE.len() as u64));
        if let Err(error) = written {
            tracing::debug!(%error, "housekeeping stamp is unusable; the job runs again tomorrow");
        }
    }
}

/// Lets the caller run `job` if it is due, which also claims the next `every` across the processes sharing `home`.
/// The claim lands before the job runs, so one that is killed waits its turn instead of costing every start another scan.
/// That wait is a day at most: a job with a longer interval ends with [`Claim::done`].
pub(crate) fn claim(home: &Path, job: &str, every: Duration) -> Option<Claim> {
    // Unit tests open sessions in the home of whoever runs them, which is not theirs to clean
    if cfg!(test) && home == distill_config::distill_home() {
        return None;
    }
    try_claim(&home.join("housekeeping").join(job), every).unwrap_or_else(|error| {
        tracing::debug!(job, %error, "housekeeping stamp is unusable; skipping the job");
        None
    })
}

fn try_claim(stamp: &Path, every: Duration) -> std::io::Result<Option<Claim>> {
    if let Some(dir) = stamp.parent() {
        distill_config::create_dir_all_owner_only(dir)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(stamp)?;
    // A home whose filesystem has no locks still gets its housekeeping; at worst two processes both do it
    if matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
        return Ok(None);
    }
    let modified = file.metadata()?.modified()?;
    let mut state = String::new();
    file.read_to_string(&mut state)?;
    let every = if state == DONE { every } else { every.min(DAY) };
    // An empty stamp is the one just created above. A stamp from the future is a clock that moved back, not a recent run
    let claimed = !state.is_empty() && modified.elapsed().is_ok_and(|age| age < every);
    if claimed {
        return Ok(None);
    }
    file.rewind()?;
    file.write_all(b"claimed\n")?;
    Ok(Some(Claim(file)))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    const A_DAY_AND_A_BIT: Duration = Duration::from_secs(24 * 60 * 60 + 1);

    fn set_stamp(home: &Path, job: &str, at: SystemTime) {
        OpenOptions::new()
            .write(true)
            .open(home.join("housekeeping").join(job))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    /// Asks for a while, because a process that another test starts at this moment holds a copy of the lock until it runs its program.
    fn claim_soon(home: &Path, job: &str, every: Duration) -> Option<Claim> {
        (0..100).find_map(|_| {
            let claim = claim(home, job, every);
            if claim.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            claim
        })
    }

    fn is_due(home: &Path, job: &str, every: Duration) -> bool {
        claim_soon(home, job, every).is_some()
    }

    /// Every conversation is its own process, so a scan gated per process still runs once per conversation opened.
    #[test]
    fn a_job_runs_once_per_interval_whoever_asks() {
        let home = tempfile::tempdir().unwrap();
        assert!(is_due(home.path(), "scan", DAY));
        assert!(claim(home.path(), "scan", DAY).is_none());
        assert!(
            is_due(home.path(), "other", DAY),
            "jobs do not share a claim"
        );

        set_stamp(home.path(), "scan", SystemTime::now() - A_DAY_AND_A_BIT);
        assert!(is_due(home.path(), "scan", DAY));
        assert!(claim(home.path(), "scan", DAY).is_none());
    }

    /// Reading every conversation can outlast the process that does it, and most months would pass without a finished run.
    #[test]
    fn a_monthly_job_that_was_cut_short_is_tried_again_the_next_day() {
        const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
        let home = tempfile::tempdir().unwrap();
        assert!(is_due(home.path(), "scan", MONTH));
        assert!(claim(home.path(), "scan", MONTH).is_none());
        set_stamp(home.path(), "scan", SystemTime::now() - A_DAY_AND_A_BIT);

        claim_soon(home.path(), "scan", MONTH).unwrap().done();
        set_stamp(home.path(), "scan", SystemTime::now() - A_DAY_AND_A_BIT);
        assert!(claim(home.path(), "scan", MONTH).is_none());
        set_stamp(
            home.path(),
            "scan",
            SystemTime::now() - A_DAY_AND_A_BIT - MONTH,
        );
        assert!(is_due(home.path(), "scan", MONTH));
    }

    /// A laptop that sleeps in the middle of a job wakes up to finish it days later.
    #[test]
    fn a_job_that_still_runs_is_not_started_again() {
        let home = tempfile::tempdir().unwrap();
        let running = claim(home.path(), "scan", DAY).unwrap();
        set_stamp(home.path(), "scan", SystemTime::now() - A_DAY_AND_A_BIT);
        assert!(claim(home.path(), "scan", DAY).is_none());
        drop(running);
        assert!(is_due(home.path(), "scan", DAY));
    }

    /// Tests open sessions in the default home, and the housekeeping of an unreleased version is not something to try on real data.
    #[test]
    fn a_unit_test_never_cleans_the_home_of_whoever_runs_it() {
        assert!(claim(&distill_config::distill_home(), "scan", DAY).is_none());
    }

    /// A stamp ahead of the clock would otherwise switch the housekeeping off until the clock catches up.
    #[test]
    fn a_clock_that_moved_back_does_not_stop_the_job() {
        let home = tempfile::tempdir().unwrap();
        assert!(is_due(home.path(), "scan", DAY));
        set_stamp(home.path(), "scan", SystemTime::now() + 30 * DAY);
        assert!(is_due(home.path(), "scan", DAY));
    }
}
