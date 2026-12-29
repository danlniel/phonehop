//! One backup or restore per phone at a time, and one page.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::journal::Journal;
use crate::{Error, Result, private};

pub(super) const PHONE_BUSY: &str = "another phonehop is working on this phone";

/// Held for a whole backup or restore, or while a page is open. Dropping it, or a crash,
/// releases it.
#[derive(Debug)]
pub struct Lock {
    file: File,
}

impl Drop for Lock {
    /// Closing the file is not enough while a child process just being started still has a
    /// copy of it.
    fn drop(&mut self) {
        let _ = fs4::fs_std::FileExt::unlock(&self.file);
    }
}

/// How many jobs may read an iPhone backup at the same time.
const PASS_THROUGH: u32 = 4;
/// How long a job waits for one that only tidies up in the last free place.
const A_MOMENT: Duration = Duration::from_secs(1);

impl Journal {
    /// The path of a folder for what passes through this computer, which is not there yet. It
    /// is the caller's as long as the lock is held. What a killed phonehop left is deleted.
    pub(crate) fn pass_through(&self) -> Result<(PathBuf, Lock)> {
        let started = Instant::now();
        loop {
            if let Some(mine) = self.free_place()? {
                return Ok(mine);
            }
            if started.elapsed() > A_MOMENT {
                return Err(Error::Usage(format!(
                    "{PASS_THROUGH} other phonehop jobs are reading iPhone backups; wait until one is done"
                )));
            }
            std::thread::sleep(A_MOMENT / 50);
        }
    }

    /// None: each place is held, by a job or by one that tidies up there.
    fn free_place(&self) -> Result<Option<(PathBuf, Lock)>> {
        let all = self.dir.join("iphone");
        let mut mine = None;
        for n in 1..=PASS_THROUGH {
            let folder = all.join(n.to_string());
            // A place that this job does not need is only looked at when something is there: a
            // lock that is held for nothing refuses a job that starts at the same time.
            if mine.is_some() && !folder.exists() {
                continue;
            }
            let Some(lock) = lock(&all.join(format!("{n}.lock")))? else {
                continue;
            };
            if folder.exists() {
                std::fs::remove_dir_all(&folder)?;
            }
            mine.get_or_insert((folder, lock));
        }
        Ok(mine)
    }

    /// The lock of one phone; None while another phonehop holds it. Not the journal's own
    /// lock, which is only ever held for a moment while the file is read or written.
    pub fn lock_phone(&self, serial: &str) -> Result<Option<Lock>> {
        lock(&self.phone_lock_path(serial))
    }

    /// Held while a page is open in the browser: two pages would show different states of the
    /// same phones. None while another phonehop has one.
    pub fn lock_page(&self) -> Result<Option<Lock>> {
        lock(&self.dir.join("page.lock"))
    }

    /// The lock a backup or restore holds from before its first phone command to its end.
    pub fn lock_phone_for_job(&self, serial: &str) -> Result<Lock> {
        self.lock_phone(serial)?
            .ok_or_else(|| Error::Phone(format!("{PHONE_BUSY}; wait until it is done")))
    }

    /// `phones/<serial>.lock` (see `phone_file_name`).
    pub(super) fn phone_lock_path(&self, serial: &str) -> PathBuf {
        let name = phone_file_name(serial);
        self.dir.join("phones").join(format!("{name}.lock"))
    }
}

/// None while another process holds it.
fn lock(path: &Path) -> Result<Option<Lock>> {
    let named =
        |e: std::io::Error| std::io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    if let Some(dir) = path.parent() {
        private::create_dir_all(dir).map_err(named)?;
    }
    let file = private::file_options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(named)?;
    let locked = fs4::fs_std::FileExt::try_lock_exclusive(&file).map_err(named)?;
    Ok(locked.then_some(Lock { file }))
}

/// A phone's serial as a file name: a wireless serial has a `:`, which Windows refuses. What
/// is named so for a phone belongs to whoever holds its lock, which has the same name.
pub fn phone_file_name(serial: &str) -> String {
    serial
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '_',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Change;

    #[test]
    fn one_job_per_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let held = j.lock_phone("192.168.1.5:5555").unwrap();
        assert!(held.is_some());
        assert!(tmp.path().join("phones/192.168.1.5_5555.lock").exists());
        assert!(j.lock_phone("192.168.1.5:5555").unwrap().is_none());
        assert!(j.lock_phone("OTHER").unwrap().is_some());
        // The journal has its own lock: the job that holds the phone still writes to it.
        j.record("192.168.1.5:5555", Change::FrameworkStopped)
            .unwrap();
        drop(held);
        assert!(j.lock_phone("192.168.1.5:5555").unwrap().is_some());
    }

    /// A child process started at the wrong moment holds a copy of the lock's file for an
    /// instant; the lock must end with the job all the same.
    #[cfg(unix)]
    #[test]
    fn a_dropped_phone_lock_is_free_even_if_its_file_was_inherited() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let lock = journal.lock_phone("S1").unwrap().unwrap();
        let _inherited = lock.file.try_clone().unwrap();
        assert!(journal.lock_phone("S1").unwrap().is_none());
        drop(lock);
        assert!(journal.lock_phone("S1").unwrap().is_some());
    }

    /// The page has a lock of its own: jobs on phones run beside it, and in it.
    #[test]
    fn one_page_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let held = journal.lock_page().unwrap();
        assert!(held.is_some());
        assert!(journal.lock_page().unwrap().is_none());
        assert!(journal.lock_phone("S1").unwrap().is_some());
        drop(held);
        assert!(journal.lock_page().unwrap().is_some());
    }

    /// Two restores from an iPhone may run at once, for two phones. What a killed one left goes.
    #[test]
    fn each_job_has_its_own_folder_to_pass_through() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let left = tmp.path().join("iphone/2/x");
        std::fs::create_dir_all(&left).unwrap();
        let (one, _held) = journal.pass_through().unwrap();
        assert!(!left.exists() && !one.exists());
        std::fs::create_dir(&one).unwrap();
        let (two, other) = journal.pass_through().unwrap();
        assert_ne!(one, two);
        assert!(one.exists(), "it is in use");
        let more = [journal.pass_through(), journal.pass_through()];
        assert!(more.iter().all(Result::is_ok));
        assert!(journal.pass_through().is_err());
        drop(other);
        assert_eq!(journal.pass_through().unwrap().0, two);
    }

    /// Also while one of them deletes what a killed phonehop left in another place.
    #[test]
    fn jobs_that_start_together_all_find_a_place() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        for round in 0..200 {
            let left = tmp.path().join(format!("iphone/{}/x", 1 + round % 4));
            std::fs::create_dir_all(left).unwrap();
            let together = std::sync::Barrier::new(4);
            let job = || {
                together.wait();
                journal.pass_through()
            };
            let places: Vec<(PathBuf, Lock)> = std::thread::scope(|s| {
                let jobs = [(); 4].map(|()| s.spawn(job));
                let found = jobs.into_iter().map(|j| j.join().unwrap());
                found.collect::<Result<_>>().unwrap()
            });
            let different: std::collections::HashSet<_> = places.iter().map(|p| &p.0).collect();
            assert_eq!(different.len(), 4);
            assert!(places.iter().all(|(folder, _)| !folder.exists()));
        }
    }

    #[test]
    fn a_state_folder_that_cannot_be_used_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("state");
        std::fs::write(&file, b"x").unwrap();
        let err = Journal::new(&file)
            .lock_phone("S1")
            .unwrap_err()
            .to_string();
        assert!(err.contains("phones"), "{err}");
    }
}
