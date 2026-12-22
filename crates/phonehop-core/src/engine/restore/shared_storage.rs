//! Restores photos and files, one top-level folder at a time (spec §8.2 step 4, §8.5).

use std::collections::{BTreeSet, HashSet};

use crate::category::phone_tar::{BrokenFile, name_broken};
use crate::category::shared_storage::{self, PhoneFiles, RestoreRules, RestoreStats, SentFiles};
use crate::device::Device;
use crate::device::storage::{free_space, free_space_if_told, storage_key};
use crate::engine::job_run::{JobRun, megabytes};
use crate::engine::{RestoreJob, RestorePlan};
use crate::format::{BackupDir, PartInfo};
use crate::journal::{self, Change, Journal, RestoreLog};
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};
use crate::time::now_secs;
use crate::{Error, Result};

fn count_files(n: u64) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

/// One warning per file a broken stream may have left cut short on the phone. Pipe and adb
/// buffers mean the cut can also be in a file written just before.
fn cut_short_warnings(files: &BTreeSet<String>) -> impl Iterator<Item = String> + '_ {
    files.iter().map(|p| {
        format!(
            "{p} may be cut short on the phone (so may a file written just before it): delete it there and run the restore again"
        )
    })
}

/// The error about `broken` files, at least one.
fn not_whole(broken: &[BrokenFile]) -> String {
    format!(
        "{} not whole on the phone: {}. Run the restore again to replace what is broken.",
        count_files(broken.len() as u64),
        name_broken(broken)
    )
}

/// The folders a restore writes to, and what the phone had before the job.
pub(super) struct Folders {
    /// Item name and parts of each folder.
    items: Vec<(String, Vec<PartInfo>)>,
    /// Identical files are skipped, others are kept or replaced. Later tries compare with
    /// this, too: a file that an earlier one left half-written is ours to replace, not the
    /// phone's own version.
    on_phone: PhoneFiles,
    free: u64,
}

impl Folders {
    /// Looks at the phone, and refuses when the backup cannot fit.
    pub fn check(dev: &dyn Device, plan: &RestorePlan, space_reserve: u64) -> Result<Folders> {
        let names: Vec<String> = plan
            .media
            .iter()
            .map(|(_, parts)| folder_of(parts).to_string())
            .collect();
        let on_phone = shared_storage::list_files(dev, &names)?;
        let items = plan.media.iter().zip(&names).map(|((_, parts), name)| {
            let item = parts[0].category.item(name);
            (item, parts.clone())
        });
        let folders = Folders {
            items: items.collect(),
            on_phone,
            free: free_space(dev)?,
        };
        // The backup's total is what gets written only when the phone has none of these
        // files; otherwise the guard in the stream decides, file by file.
        let needed = folders.bytes().saturating_add(space_reserve);
        if !folders.is_empty() && folders.on_phone.files.is_empty() && needed > folders.free {
            return Err(Error::NoSpace {
                needed,
                available: folders.free,
            });
        }
        Ok(folders)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.items.iter().map(|(_, parts)| size_of(parts)).sum()
    }

    /// `after_installs`: apps were installed since `check` looked at the free space.
    pub fn restore(
        &self,
        run: &mut JobRun,
        dir: &BackupDir,
        job: &RestoreJob<'_>,
        after_installs: bool,
        backup_id: String,
    ) -> Result<()> {
        let dev = run.dev;
        let mut written = WrittenFiles::open(run, &job.journal, backup_id)?;
        let free = if after_installs {
            free_space_if_told(dev)
                .ok()
                .flatten()
                .map_or(self.free, |now| now.min(self.free))
        } else {
            self.free
        };
        let mut space_left = free.saturating_sub(job.space_reserve);
        let mut restored: Vec<String> = Vec::new();
        let mut phone_gone = false;
        // A folder failed after files went into its stream: one may be cut short on the phone.
        let mut unfinished = false;
        // Files known not to be whole.
        let mut broken: Vec<String> = Vec::new();
        let mut finished_folders: HashSet<String> = HashSet::new();
        let mut whole_folders: Vec<SentFiles> = Vec::new();
        for (item, parts) in &self.items {
            let category = parts[0].category;
            if run.stopped_before(item, category) {
                continue;
            }
            let total = size_of(parts);
            run.started(item, total);
            let rules = RestoreRules {
                on_phone: &self.on_phone,
                conflict: job.conflict,
                space_left,
                cut_short: &written.cut_short,
            };
            // Over all tries: what was sent, and the most space that one took.
            let mut sent = SentFiles::default();
            let mut space_used = 0u64;
            let mut stats = RestoreStats::default();
            let result = run.with_retry(item, total, |progress| {
                stats = RestoreStats::default();
                let result = shared_storage::restore(
                    dev,
                    dir.series(parts),
                    &rules,
                    &mut sent,
                    &mut stats,
                    progress,
                    &mut |path| written.log.append(path),
                );
                space_used = space_used.max(stats.space_used);
                result
            });
            unfinished |= !sent.is_empty() && (result.is_err() || stats.full);
            broken.extend(stats.broken.iter().map(|f| f.path.clone()));
            if result.is_ok() && !stats.full {
                finished_folders.insert(storage_key(folder_of(parts), dev.info().sdk));
            }
            // Whatever an attempt wrote takes space, even when the folder then failed.
            space_left = space_left.saturating_sub(space_used);
            let mut warnings = stats.warnings;
            match result {
                Ok(()) => {
                    warnings.extend(cut_short_warnings(sent.cut_short()));
                    restored.extend(stats.restored);
                    if stats.full {
                        if !stats.broken.is_empty() {
                            warnings.push(not_whole(&stats.broken));
                        }
                        run.stop("the phone is full".into());
                        run.finish(ItemReport {
                            item: item.clone(),
                            category,
                            outcome: Outcome::Failed {
                                error: format!(
                                    "the phone is full: {} restored, {} not restored. Free up space and run the restore again; files already there are skipped.",
                                    count_files(stats.files),
                                    count_files(stats.not_restored)
                                ),
                            },
                            warnings,
                        });
                    } else if !stats.broken.is_empty() {
                        run.finish(ItemReport {
                            item: item.clone(),
                            category,
                            outcome: Outcome::Failed {
                                error: not_whole(&stats.broken),
                            },
                            warnings,
                        });
                    } else {
                        whole_folders.push(sent);
                        let detail = format!(
                            "{} files restored ({}), {} already there, {} kept the phone's own version",
                            stats.files,
                            megabytes(stats.bytes),
                            stats.identical,
                            stats.conflicts
                        );
                        run.done(item, category, detail, warnings);
                    }
                }
                Err(e) => {
                    phone_gone |= matches!(e, Error::DeviceGone(_) | Error::PhoneNotReady(_));
                    let cut_short = cut_short_warnings(sent.cut_short()).collect();
                    run.fail_with(item, category, &e, cut_short);
                }
            }
        }
        // Every folder finished, or failed before sending a file: this run leaves nothing cut
        // short but what it knows. Otherwise the next restore of this backup replaces whatever
        // was sent. A phone lost from here on changes nothing about those files.
        let finished = !run.has_stopped() && !phone_gone && !unfinished;
        if !restored.is_empty() && !phone_gone {
            broken.extend(refresh_gallery(run, &restored, &whole_folders));
        }
        if finished {
            broken.extend(written.earlier_outside(&finished_folders, dev.info().sdk));
            written.forget_all_but(&job.journal, dev, &broken)?;
        }
        Ok(())
    }
}

/// The top-level folder that these parts hold.
fn folder_of(parts: &[PartInfo]) -> &str {
    let series = &parts[0].series;
    series.strip_prefix("media/").unwrap_or(series)
}

fn size_of(parts: &[PartInfo]) -> u64 {
    parts.iter().map(|p| p.uncompressed_bytes).sum()
}

/// Shows the restored files in the gallery, then looks once more whether the files of these
/// folders are whole: an emulator had an empty file after this step once. Returns those that
/// are not.
fn refresh_gallery(run: &mut JobRun, restored: &[String], folders: &[SentFiles]) -> Vec<String> {
    let dev = run.dev;
    let mut broken: Vec<BrokenFile> = Vec::new();
    let scanned = run.retry("media-scan", || {
        shared_storage::gallery::refresh(dev, restored)
    });
    let outcome = match scanned {
        Ok(()) => {
            let checked = folders.iter().try_for_each(|sent| {
                broken.extend(run.retry("media-scan", || sent.check(dev))?.broken);
                Ok::<(), Error>(())
            });
            match checked {
                _ if !broken.is_empty() => Outcome::Failed {
                    error: not_whole(&broken),
                },
                Ok(()) => Outcome::Done {
                    detail: "gallery and file apps will show the restored files".into(),
                },
                Err(e) => Outcome::Failed {
                    error: format!("{e}; the restored files could not be checked again"),
                },
            }
        }
        Err(e) => Outcome::Failed {
            error: format!("{e}; restart the phone to make restored photos appear"),
        },
    };
    run.finish(ItemReport {
        item: "media-scan".into(),
        category: CategoryId::Photos,
        outcome,
        warnings: vec![],
    });
    broken.into_iter().map(|f| f.path).collect()
}

/// The files that restores of this backup were writing: earlier ones that were cut short,
/// and this one.
struct WrittenFiles {
    log: RestoreLog,
    backup_id: String,
    /// Journal entry and log file of each of those restores; this one is the last.
    entries: Vec<(u64, String)>,
    /// What the earlier ones were writing.
    earlier: BTreeSet<String>,
    /// The same by `storage_key`: ours to replace (spec §8.5).
    cut_short: HashSet<String>,
}

impl WrittenFiles {
    /// Reads the earlier logs and starts this job's. Only when the restore really starts: a
    /// refused one leaves nothing to finish.
    fn open(run: &mut JobRun, journal: &Journal, backup_id: String) -> Result<WrittenFiles> {
        let info = run.dev.info();
        let serial = &info.serial;
        let mut earlier: BTreeSet<String> = BTreeSet::new();
        let mut entries: Vec<(u64, String)> = Vec::new();
        for e in journal.pending(serial)? {
            if let Change::RestoreFiles { backup, log } = &e.change {
                if *backup == backup_id {
                    earlier.extend(journal::read_log(&journal.log_path(log))?);
                    entries.push((e.id, log.clone()));
                }
            }
        }
        let cut_short: HashSet<String> = earlier.iter().map(|p| storage_key(p, info.sdk)).collect();
        if !cut_short.is_empty() {
            run.notice(format!(
                "An earlier restore of this backup was cut short; {} file(s) it was writing are replaced if they differ.",
                cut_short.len()
            ));
        }
        let (log, id, name) = start_log(journal, serial, &backup_id, "")?;
        entries.push((id, name));
        Ok(WrittenFiles {
            log,
            backup_id,
            entries,
            earlier,
            cut_short,
        })
    }

    /// What earlier restores were writing in other folders than these (by `storage_key`).
    fn earlier_outside(&self, folders: &HashSet<String>, sdk: u32) -> Vec<String> {
        let top = |path: &str| storage_key(path.split('/').next().unwrap_or(path), sdk);
        let others = self.earlier.iter().filter(|p| !folders.contains(&top(p)));
        others.cloned().collect()
    }

    /// Nothing is left cut short on the phone but these files. The next restore replaces only
    /// them: the user may have changed the others until then.
    fn forget_all_but(self, journal: &Journal, dev: &dyn Device, left: &[String]) -> Result<()> {
        if !left.is_empty() {
            let serial = &dev.info().serial;
            let (mut log, ..) = start_log(journal, serial, &self.backup_id, "-left")?;
            for path in left {
                log.append(path)?;
            }
        }
        for (id, log) in self.entries {
            let _ = std::fs::remove_file(journal.log_path(&log));
            journal.clear(id)?;
        }
        Ok(())
    }
}

/// A new log and its journal entry: the log, the number of the entry and the log's name.
fn start_log(
    journal: &Journal,
    serial: &str,
    backup_id: &str,
    kind: &str,
) -> Result<(RestoreLog, u64, String)> {
    let name = format!("restore-{}-{}{kind}.log", now_secs(), std::process::id());
    let log = RestoreLog::create(&journal.log_path(&name))?;
    let change = Change::RestoreFiles {
        backup: backup_id.to_string(),
        log: name.clone(),
    };
    let id = journal.record(serial, change)?;
    Ok((log, id, name))
}
