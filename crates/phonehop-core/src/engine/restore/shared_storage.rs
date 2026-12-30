//! Restores photos, files and app media, one folder at a time.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::category::phone_tar::{BrokenFile, name_broken};
use crate::category::shared_storage::gallery::Refreshed;
use crate::category::shared_storage::{
    self, PhoneFiles, RestoreRules, RestoreStats, SendLog, SentFiles, Taken,
};
use crate::device::Device;
use crate::device::clock::PhoneClock;
use crate::device::storage::{free_space, free_space_if_told, storage_key};
use crate::engine::job_run::{JobRun, megabytes};
use crate::engine::restore::parts::Parts;
use crate::engine::restore::plan::folder_of;
use crate::engine::{RestoreJob, RestorePlan};
use crate::format::PartInfo;
use crate::journal::{self, Change, Journal, LoggedFile, LoggedStream, RestoreLog};
use crate::model::category::{CategoryId, item_folder};
use crate::model::report::{ItemReport, Outcome};
use crate::model::source::Source;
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
fn cut_short_warnings(
    files: &BTreeSet<String>,
    source: Source,
) -> impl Iterator<Item = String> + '_ {
    let job = source.job();
    files.iter().map(move |p| {
        format!("{p} may be cut short on the phone: run the {job} again to finish it")
    })
}

/// The run that uses this one's notes.
fn next_one(source: Source) -> &'static str {
    match source {
        Source::Backup => "the next restore of this backup",
        Source::OldPhone => "the next move between these phones",
    }
}

/// The phone's clock now, asked again: it may have jumped since the restore began.
fn phone_now(dev: &dyn Device, before: &PhoneClock) -> Option<u64> {
    PhoneClock::read(dev).map_or(before.now(), |c| c.now())
}

/// Up to five paths, and how many more.
fn named(paths: &[String]) -> String {
    let mut text = paths[..paths.len().min(5)].join(", ");
    if paths.len() > 5 {
        text.push_str(&format!(" and {} more", paths.len() - 5));
    }
    text
}

/// The error about `broken` files, at least one.
fn not_whole(broken: &[BrokenFile], source: Source) -> String {
    format!(
        "{} not whole on the phone: {}. Run the {} again to replace what is broken.",
        count_files(broken.len() as u64),
        name_broken(broken),
        source.job()
    )
}

/// The folders a restore writes to, and what the phone had before the job.
pub(in crate::engine) struct Folders {
    /// Item name and parts of each folder.
    items: Vec<(String, Vec<PartInfo>)>,
    /// App media that the phone does not let phonehop look at, by item name: nothing is sent
    /// there, and the rest of the backup is still restored.
    refused: HashMap<String, Error>,
    /// Tells whether the backup fits, and which files earlier restores left cut short. What is
    /// kept or replaced goes by a second look, right before a folder is sent (see
    /// `shared_storage::restore`).
    on_phone: PhoneFiles,
    free: u64,
    clock: PhoneClock,
    /// What earlier restores of this backup that were cut short left.
    earlier: EarlierLogs,
}

impl Folders {
    /// Looks at the phone and at what earlier restores of `backup_id` left, before anything
    /// changes; refuses when the backup cannot fit.
    pub fn check(
        dev: &dyn Device,
        plan: &RestorePlan,
        space_reserve: u64,
        journal: &Journal,
        backup_id: &str,
    ) -> Result<Folders> {
        let mut items = Vec::new();
        let mut on_phone = PhoneFiles::default();
        let mut refused = HashMap::new();
        for (series, parts) in &plan.media {
            let (folder, category) = (folder_of(series), parts[0].category);
            let item = category.folder_item(&folder);
            match shared_storage::list_target(dev, &folder) {
                Ok(found) => on_phone.extend(found),
                Err(e @ Error::Command { .. }) if category == CategoryId::AppMedia => {
                    refused.insert(item.clone(), e);
                }
                Err(e) => return Err(e),
            }
            items.push((item, parts.clone()));
        }
        let earlier = EarlierLogs::read(journal, dev, backup_id, &on_phone)?;
        let folders = Folders {
            items,
            refused,
            on_phone,
            free: free_space(dev)?,
            clock: PhoneClock::read(dev)?,
            earlier,
        };
        // The backup's total is what gets written only when the phone has none of these
        // files; otherwise the guard in the stream decides, file by file.
        let needed = folders.bytes().saturating_add(space_reserve);
        let sends = folders.to_send().next().is_some();
        if sends && folders.on_phone.files.is_empty() && needed > folders.free {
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

    fn to_send(&self) -> impl Iterator<Item = &(String, Vec<PartInfo>)> {
        let items = self.items.iter();
        items.filter(|(item, _)| !self.refused.contains_key(item))
    }

    /// Without what the phone refuses: nothing is sent there.
    pub fn bytes(&self) -> u64 {
        self.to_send().map(|(_, parts)| size_of(parts)).sum()
    }

    /// `after_apps`: apps or their data took room since `check` looked at the free space.
    /// `media_warnings`: what to say about items of app media (`apps::media_warnings`).
    pub fn restore(
        &self,
        run: &mut JobRun,
        src: &dyn Parts,
        job: &RestoreJob<'_>,
        after_apps: bool,
        media_warnings: &BTreeMap<String, String>,
        backup_id: String,
    ) {
        let dev = run.dev;
        let source = src.source();
        if !self.earlier.cut_paths.is_empty() {
            run.notice(format!(
                "An earlier run was cut short; it was writing {}: replaced if it differs from the original.",
                named(&self.earlier.cut_paths)
            ));
        }
        let mut written = ThisRun {
            journal: &job.journal,
            serial: dev.info().serial.clone(),
            backup_id,
            log: None,
            stream: None,
            current: None,
        };
        let free = if after_apps {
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
        // By folder as this phone compares names.
        let mut taken: HashMap<String, Taken> = HashMap::new();
        for (item, parts) in &self.items {
            let category = parts[0].category;
            if run.stopped_before(item, category) {
                continue;
            }
            if let Some(e) = self.refused.get(item) {
                run.fail(item, category, e);
                continue;
            }
            let total = size_of(parts);
            run.started(item, total);
            let (top, sdk) = (folder_of(&parts[0].series), dev.info().sdk);
            let top = storage_key(&shared_storage::new_path(&top, sdk).unwrap_or(top), sdk);
            let others = taken.remove(&top).unwrap_or_default();
            let rules = RestoreRules {
                on_phone: &self.on_phone,
                conflict: job.conflict,
                space_left,
                cut_short: &self.earlier.cut_short,
                taken: &others,
                stop: &job.stop,
            };
            // Over all tries: what was sent, and the most space that one took.
            let mut sent = SentFiles::default();
            let mut space_used = 0u64;
            let mut stats = RestoreStats::default();
            let result = run.with_retry(item, total, |progress| {
                stats = RestoreStats::default();
                let result = shared_storage::restore(
                    dev,
                    src.entries(parts),
                    &rules,
                    &mut sent,
                    &mut stats,
                    progress,
                    &mut written,
                );
                space_used = space_used.max(stats.space_used);
                result
            });
            let mut others = others;
            others.add(&stats.accepted);
            taken.insert(top.clone(), others);
            unfinished |= !sent.is_empty() && (result.is_err() || stats.full);
            for f in &stats.broken {
                remember_broken(run, &mut written, &f.path, &self.clock, source);
                broken.push(f.path.clone());
            }
            if result.is_ok() && !stats.full {
                finished_folders.insert(top);
            }
            // Whatever an attempt wrote takes space, even when the folder then failed.
            space_left = space_left.saturating_sub(space_used);
            let mut warnings = stats.warnings;
            warnings.extend(media_warnings.get(item).cloned());
            match result {
                Ok(()) => {
                    warnings.extend(cut_short_warnings(sent.cut_short(), source));
                    restored.extend(stats.restored);
                    if stats.full {
                        if !stats.broken.is_empty() {
                            warnings.push(not_whole(&stats.broken, source));
                        }
                        run.stop("the phone is full".into());
                        run.finish(ItemReport {
                            item: item.clone(),
                            category,
                            outcome: Outcome::Failed {
                                error: format!(
                                    "the phone is full: {} {done}, {} not {done}. Free up space and run the {} again; files already there are skipped.",
                                    count_files(stats.files),
                                    count_files(stats.not_restored),
                                    source.job(),
                                    done = source.done(),
                                ),
                            },
                            warnings,
                        });
                    } else if !stats.broken.is_empty() {
                        run.finish(ItemReport {
                            item: item.clone(),
                            category,
                            outcome: Outcome::Failed {
                                error: not_whole(&stats.broken, source),
                            },
                            warnings,
                        });
                    } else if !stats.unread.is_empty() {
                        whole_folders.push(sent);
                        run.finish(ItemReport {
                            item: item.clone(),
                            category,
                            outcome: Outcome::Failed {
                                error: format!(
                                    "{} could not be read in the iPhone backup: {}. The others are on the phone: {} {}, {} already there.",
                                    count_files(stats.unread.len() as u64),
                                    named(&stats.unread),
                                    count_files(stats.files),
                                    source.done(),
                                    stats.identical
                                ),
                            },
                            warnings,
                        });
                    } else {
                        whole_folders.push(sent);
                        let detail = format!(
                            "{} files {} ({}), {} already there, {} kept the phone's own version",
                            stats.files,
                            source.done(),
                            megabytes(stats.bytes),
                            stats.identical,
                            stats.conflicts
                        );
                        run.done(item, category, detail, warnings);
                    }
                }
                Err(e) => {
                    // What tar wrote before it failed is on the phone, and the gallery should
                    // know.
                    restored.extend(stats.restored);
                    phone_gone |= matches!(e, Error::DeviceGone(_) | Error::PhoneNotReady(_));
                    let cut_short = cut_short_warnings(sent.cut_short(), source).collect();
                    run.fail_with(item, category, &e, cut_short);
                }
            }
        }
        // Every folder finished, or failed before sending a file: this run leaves nothing cut
        // short but what it knows. Otherwise the next restore of this backup replaces whatever
        // was sent. A phone lost from here on changes nothing about those files.
        let finished = !run.has_stopped() && !phone_gone && !unfinished;
        if !restored.is_empty() && !phone_gone {
            for path in refresh_gallery(run, &restored, &whole_folders, source) {
                remember_broken(run, &mut written, &path, &self.clock, source);
                broken.push(path);
            }
        }
        if finished {
            let sdk = dev.info().sdk;
            let mut left: Vec<LoggedStream> = broken
                .iter()
                .map(|path| LoggedStream {
                    folder: Some(item_folder(path).to_string()),
                    files: vec![LoggedFile {
                        path: path.clone(),
                        size: None,
                        mtime: None,
                        was: None,
                    }],
                    until: phone_now(dev, &self.clock),
                    ..LoggedStream::default()
                })
                .collect();
            left.extend(self.earlier.outside(&finished_folders, sdk));
            let entries = self.earlier.entries.iter().cloned();
            if let Err(e) = written.forget_all_but(entries, &left) {
                run.notice(format!(
                    "phonehop could not tidy up its own notes about this {} ({e}); {} may keep files it {} now as the phone's own",
                    source.job(),
                    next_one(source),
                    source.done()
                ));
            }
        }
    }
}

/// A file found not whole on the phone goes into this run's log at once, as a stream of its
/// own: whether this run ends well or not, the next one replaces it.
fn remember_broken(
    run: &mut JobRun,
    written: &mut ThisRun,
    path: &str,
    clock: &PhoneClock,
    source: Source,
) {
    if let Err(e) = written.broken(path, phone_now(run.dev, clock)) {
        run.notice(format!(
            "phonehop could not note that {path} is not whole ({e}); delete it on the phone before {}",
            next_one(source)
        ));
    }
}

fn size_of(parts: &[PartInfo]) -> u64 {
    parts.iter().map(|p| p.uncompressed_bytes).sum()
}

/// Shows the restored files in the gallery, then looks once more whether the files of these
/// folders are whole: an emulator had an empty file after this step once. Returns those that
/// are not. Android's scan gets a limit of its own: when it runs out, the files are on the
/// phone, and the gallery shows them later.
fn refresh_gallery(
    run: &mut JobRun,
    restored: &[String],
    folders: &[SentFiles],
    source: Source,
) -> Vec<String> {
    let dev = run.dev;
    let mut broken: Vec<BrokenFile> = Vec::new();
    let done = source.done();
    run.started("media-scan", 0);
    run.notice(format!(
        "{} is adding the {done} files to its gallery. This can take a few minutes.",
        source.phone_starts()
    ));
    let scanned = run.retry("media-scan", || {
        let limit = shared_storage::gallery::SCAN_LIMIT;
        shared_storage::gallery::refresh(dev, restored, limit)
    });
    let mut warnings = Vec::new();
    let outcome = match scanned {
        Ok(refreshed) => {
            let checked = folders.iter().try_for_each(|sent| {
                broken.extend(run.retry("media-scan", || sent.check(dev))?.broken);
                Ok::<(), Error>(())
            });
            match checked {
                _ if !broken.is_empty() => Outcome::Failed {
                    error: not_whole(&broken, source),
                },
                Ok(()) if refreshed == Refreshed::OutOfTime => {
                    warnings.push(format!(
                        "The gallery may take a few minutes, or a restart of {}, to show the {done} files: Android had not finished adding them after {} minutes.",
                        source.phone(),
                        shared_storage::gallery::SCAN_LIMIT.as_secs() / 60
                    ));
                    Outcome::Done {
                        detail: format!("the {done} files are on {}", source.phone()),
                    }
                }
                Ok(()) => Outcome::Done {
                    detail: format!("gallery and file apps will show the {done} files"),
                },
                Err(e) => Outcome::Failed {
                    error: format!("{e}; the {done} files could not be checked again"),
                },
            }
        }
        Err(e) => Outcome::Failed {
            error: format!(
                "{e}; restart {} to make {done} photos appear",
                source.phone()
            ),
        },
    };
    run.finish(ItemReport {
        item: "media-scan".into(),
        category: CategoryId::Photos,
        outcome,
        warnings,
    });
    broken.into_iter().map(|f| f.path).collect()
}

/// The logs that earlier restores of this backup left because they were cut short.
#[derive(Default)]
struct EarlierLogs {
    /// Journal entry and log file of each.
    entries: Vec<(u64, String)>,
    streams: Vec<LoggedStream>,
    /// What they left cut short in the folders of this run, by `storage_key`: ours to
    /// replace.
    cut_short: HashSet<String>,
    /// The same by path, sorted.
    cut_paths: Vec<String>,
}

impl EarlierLogs {
    fn read(
        journal: &Journal,
        dev: &dyn Device,
        backup_id: &str,
        on_phone: &PhoneFiles,
    ) -> Result<EarlierLogs> {
        let info = dev.info();
        let mut logs = EarlierLogs::default();
        for e in journal.pending(&info.serial)? {
            if let Change::RestoreFiles { backup, log } = &e.change {
                if *backup == backup_id {
                    logs.streams
                        .extend(journal::read_log(&journal.log_path(log))?);
                    logs.entries.push((e.id, log.clone()));
                }
            }
        }
        logs.cut_short = shared_storage::resume(&logs.streams, &on_phone.files, info.sdk).cut_short;
        let paths = logs.streams.iter().flat_map(|s| &s.files).map(|f| &f.path);
        let cut: BTreeSet<&String> = paths
            .filter(|p| logs.cut_short.contains(&storage_key(p, info.sdk)))
            .collect();
        logs.cut_paths = cut.into_iter().cloned().collect();
        Ok(logs)
    }

    /// What they say about other folders than these (by `storage_key`), as it was.
    fn outside(&self, folders: &HashSet<String>, sdk: u32) -> Vec<LoggedStream> {
        let top = |path: &str| storage_key(item_folder(path), sdk);
        let mut out = Vec::new();
        for s in &self.streams {
            let mut s = s.clone();
            match &s.folder {
                Some(folder) if folders.contains(&storage_key(folder, sdk)) => continue,
                Some(_) => {}
                // An older log has no streams: keep its files of the other folders.
                None => s.files.retain(|f| !folders.contains(&top(&f.path))),
            }
            if !s.files.is_empty() {
                out.push(s);
            }
        }
        out
    }
}

/// This run's log, made when its first file goes out: a run that sends nothing leaves no
/// entry behind.
struct ThisRun<'a> {
    journal: &'a Journal,
    serial: String,
    backup_id: String,
    /// The log, its journal entry and its name.
    log: Option<(RestoreLog, u64, String)>,
    /// A stream that began and has no file in the log yet, with its start.
    stream: Option<(String, Option<u64>)>,
    /// The stream that began last, with its start.
    current: Option<(String, Option<u64>)>,
}

impl ThisRun<'_> {
    /// This file is not whole on the phone.
    fn broken(&mut self, path: &str, until: Option<u64>) -> Result<()> {
        // The stream it was in is over.
        self.stream = None;
        let stream = LoggedStream {
            folder: Some(item_folder(path).to_string()),
            files: vec![LoggedFile {
                path: path.to_string(),
                size: None,
                mtime: None,
                was: None,
            }],
            until,
            ..LoggedStream::default()
        };
        self.log()?.copy(&stream)
    }

    fn log(&mut self) -> Result<&mut RestoreLog> {
        if self.log.is_none() {
            let started = start_log(self.journal, &self.serial, &self.backup_id, "")?;
            self.log = Some(started);
        }
        Ok(&mut self.log.as_mut().expect("made above").0)
    }

    /// Nothing is left cut short on the phone but what `left` names. The next restore
    /// replaces only that: the user may have changed the other files until then.
    fn forget_all_but(
        self,
        earlier: impl Iterator<Item = (u64, String)>,
        left: &[LoggedStream],
    ) -> Result<()> {
        if !left.is_empty() {
            let (mut log, ..) = start_log(self.journal, &self.serial, &self.backup_id, "-left")?;
            for s in left {
                log.copy(s)?;
            }
        }
        let this = self.log.map(|(_, id, name)| (id, name));
        for (id, log) in earlier.chain(this) {
            let _ = std::fs::remove_file(self.journal.log_path(&log));
            self.journal.clear(id)?;
        }
        Ok(())
    }
}

impl SendLog for ThisRun<'_> {
    fn stream(&mut self, folder: &str, from: Option<u64>) -> Result<()> {
        self.stream = Some((folder.to_string(), from));
        self.current = self.stream.clone();
        Ok(())
    }

    fn not_theirs(&mut self, path: &str, phone_secs: Option<u64>) -> Result<()> {
        // Logged as a file that is not whole, which the next run replaces (`resume`).
        self.broken(path, phone_secs)?;
        // The stream's next file goes into a new part of it.
        self.stream = self.current.clone();
        Ok(())
    }

    fn whole(&mut self) -> Result<()> {
        match &mut self.log {
            Some((log, ..)) if self.stream.is_none() => log.whole(),
            _ => Ok(()),
        }
    }

    fn file(&mut self, path: &str, size: u64, mtime: u64, was: Option<(u64, u64)>) -> Result<()> {
        let began = self.stream.take();
        let log = self.log()?;
        if let Some((folder, from)) = began {
            log.stream(&folder, from)?;
        }
        log.file(path, size, mtime, was)
    }

    fn until(&mut self, phone_secs: u64) -> Result<()> {
        match &mut self.log {
            // A stream that sent no file yet has nothing to date.
            Some((log, ..)) if self.stream.is_none() => log.until(phone_secs),
            _ => Ok(()),
        }
    }
}

/// A new log and its journal entry: the log, the number of the entry and the log's name.
fn start_log(
    journal: &Journal,
    serial: &str,
    backup_id: &str,
    kind: &str,
) -> Result<(RestoreLog, u64, String)> {
    let stem = format!("restore-{}-{}{kind}", now_secs(), std::process::id());
    let (log, name) = RestoreLog::start(journal, &stem)?;
    let change = Change::RestoreFiles {
        backup: backup_id.to_string(),
        log: name.clone(),
    };
    let id = journal.record(serial, change)?;
    Ok((log, id, name))
}
