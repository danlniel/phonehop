//! Restores photos and files, one top-level folder at a time (spec §8.2 step 4, §8.5).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::category::shared_storage::{self, RestoreRules, RestoreStats};
use crate::device::Device;
use crate::device::storage::{free_space, free_space_if_told};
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

/// The folders a restore writes to, and what the phone had before the job.
pub(super) struct Folders {
    /// Item name and parts of each folder.
    items: Vec<(String, Vec<PartInfo>)>,
    /// Identical files are skipped, others are kept or replaced. Also for a retry: a file a
    /// broken stream left half-written is ours to replace, not the phone's own version.
    on_phone: HashMap<String, (u64, u64)>,
    free: u64,
}

impl Folders {
    /// Looks at the phone, and refuses when the backup cannot fit.
    pub fn check(dev: &dyn Device, plan: &RestorePlan, space_reserve: u64) -> Result<Folders> {
        let names: Vec<String> = plan
            .media
            .iter()
            .map(|(s, _)| s.strip_prefix("media/").unwrap_or(s).to_string())
            .collect();
        let on_phone = if names.is_empty() {
            HashMap::new()
        } else {
            shared_storage::list_files(dev, &names)?
        };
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
        if !folders.is_empty() && folders.on_phone.is_empty() && needed > folders.free {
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
        let mut failed_mid_stream = false;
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
            // Over both attempts: whether a file went into a stream (and into the restore
            // log), the files a broken stream was writing and no later attempt finished,
            // and the most space an attempt took.
            let mut sent_any = false;
            let mut cut: BTreeSet<String> = BTreeSet::new();
            let mut space_used = 0u64;
            let mut stats = RestoreStats::default();
            let result = run.with_retry(item, total, |progress| {
                stats = RestoreStats::default();
                let sent = shared_storage::restore(
                    dev,
                    dir.series(parts),
                    &rules,
                    &mut stats,
                    progress,
                    &mut |path| {
                        sent_any = true;
                        written.log.append(path)
                    },
                );
                space_used = space_used.max(stats.space_used);
                let writing = stats.being_written.take();
                for path in &stats.restored {
                    if Some(path) != writing.as_ref() {
                        cut.remove(path);
                    }
                }
                cut.extend(writing);
                sent
            });
            failed_mid_stream |= sent_any && (result.is_err() || stats.full);
            // Whatever an attempt wrote takes space, even when the folder then failed.
            space_left = space_left.saturating_sub(space_used);
            let mut warnings = stats.warnings;
            match result {
                Ok(()) => {
                    warnings.extend(cut_short_warnings(&cut));
                    restored.extend(stats.restored);
                    if stats.full {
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
                    } else {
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
                    run.fail_with(item, category, &e, cut_short_warnings(&cut).collect());
                }
            }
        }
        let all_whole = !run.has_stopped() && !phone_gone && !failed_mid_stream;
        if !restored.is_empty() && !phone_gone {
            refresh_gallery(run, &restored);
        }
        // Every folder finished, or failed before sending a file: nothing is left cut short,
        // by this run or earlier ones. Otherwise the next restore of this backup replaces
        // those files.
        if all_whole {
            written.forget(&job.journal)?;
        }
        Ok(())
    }
}

fn size_of(parts: &[PartInfo]) -> u64 {
    parts.iter().map(|p| p.uncompressed_bytes).sum()
}

fn refresh_gallery(run: &mut JobRun, restored: &[String]) {
    let dev = run.dev;
    let scanned = run.retry("media-scan", || {
        shared_storage::gallery::refresh(dev, restored)
    });
    if let Some(e) = scanned.as_ref().err().filter(|e| e.ends_job()) {
        run.stop(e.to_string());
    }
    let outcome = match scanned {
        Ok(()) => Outcome::Done {
            detail: "gallery and file apps will show the restored files".into(),
        },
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
}

/// The files that restores of this backup were writing: earlier ones that were cut short,
/// and this one.
struct WrittenFiles {
    log: RestoreLog,
    /// Journal entry and log file of each of those restores; this one is the last.
    entries: Vec<(u64, String)>,
    /// What the earlier ones were writing, in lower case: ours to replace (spec §8.5).
    cut_short: HashSet<String>,
}

impl WrittenFiles {
    /// Reads the earlier logs and starts this job's. Only when the restore really starts: a
    /// refused one leaves nothing to finish.
    fn open(run: &mut JobRun, journal: &Journal, backup_id: String) -> Result<WrittenFiles> {
        let serial = &run.dev.info().serial;
        let mut cut_short: HashSet<String> = HashSet::new();
        let mut entries: Vec<(u64, String)> = Vec::new();
        for e in journal.pending(serial)? {
            if let Change::RestoreFiles { backup, log } = &e.change {
                if *backup == backup_id {
                    for p in journal::read_log(&journal.log_path(log))? {
                        cut_short.insert(p.to_lowercase());
                    }
                    entries.push((e.id, log.clone()));
                }
            }
        }
        if !cut_short.is_empty() {
            run.notice(format!(
                "An earlier restore of this backup was cut short; {} file(s) it was writing are replaced if they differ.",
                cut_short.len()
            ));
        }
        let name = format!("restore-{}-{}.log", now_secs(), std::process::id());
        let log = RestoreLog::create(&journal.log_path(&name))?;
        let change = Change::RestoreFiles {
            backup: backup_id,
            log: name.clone(),
        };
        let id = journal.record(serial, change)?;
        entries.push((id, name));
        Ok(WrittenFiles {
            log,
            entries,
            cut_short,
        })
    }

    /// Nothing is left cut short on the phone.
    fn forget(self, journal: &Journal) -> Result<()> {
        for (id, log) in self.entries {
            let _ = std::fs::remove_file(journal.log_path(&log));
            journal.clear(id)?;
        }
        Ok(())
    }
}
