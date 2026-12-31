//! An export: what a backup holds, as files that other programs open. It needs no phone.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::category::phone_data;
use crate::category::phone_data::export::{Names, Pages};
use crate::category::shared_storage;
use crate::engine::any_backup::AnyBackup;
use crate::engine::backup::disk_free;
use crate::engine::export::plan::{ExportPlan, Planned};
use crate::engine::job_run::megabytes;
use crate::engine::restore::incomplete::Incomplete;
use crate::engine::restore::parts::Parts;
use crate::engine::selection::nothing_to_do;
use crate::engine::temp_parts::STAGING_RESERVE_BYTES;
use crate::engine::ticker::Ticker;
use crate::export_dir::{ExportDir, Exported};
use crate::format::{Manifest, Password, SeriesKind};
use crate::journal::Journal;
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink, StepProgress};
use crate::model::report::{ItemReport, Outcome, Report};
use crate::stop::StopFlag;
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

mod plan;
mod readme;

/// Room kept free on the drive: a file takes whole blocks, and pages have text of their own.
pub const EXPORT_RESERVE_BYTES: u64 = 16 * 1024 * 1024;

/// How many names a text lists before it counts the rest.
const NAMED: usize = 8;

pub struct ExportJob {
    pub backup: PathBuf,
    pub password: Option<Password>,
    /// The export becomes a new folder in this one.
    pub to: PathBuf,
    pub only: Option<Vec<CategoryId>>,
    pub zone: Zone,
    pub free_space: fn(&Path) -> Result<u64>,
    /// The user's word to stop: looked at between two files, two messages and two kinds of data.
    pub stop: StopFlag,
    /// Beside it, what passes through from another program's backup has its folder.
    pub journal: Journal,
    /// From the backup of an iPhone: also the photos of its Hidden album.
    pub hidden_photos: bool,
}

impl ExportJob {
    pub fn new(backup: PathBuf, to: PathBuf) -> Self {
        ExportJob {
            backup,
            password: None,
            to,
            only: None,
            zone: Zone::of_this_computer(),
            free_space: disk_free,
            stop: StopFlag::default(),
            journal: Journal::in_state_dir(),
            hidden_photos: false,
        }
    }
}

/// One kind of data that a backup can give to an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportKind {
    pub category: CategoryId,
    pub bytes: u64,
    /// How many contacts, calls, events or messages; 0 for files.
    pub entries: u64,
}

/// What an export would do, for a face that shows it before the start.
#[derive(Debug, Clone, Default)]
pub struct ExportOffer {
    /// In the order of the job.
    pub kinds: Vec<ExportKind>,
    /// What stays in the backup, and why.
    pub stays: Vec<(CategoryId, String)>,
}

pub fn offer_export(manifest: &Manifest, incomplete: &Incomplete) -> Result<ExportOffer> {
    let plan = ExportPlan::of(manifest, None, incomplete)?;
    let mut offer = ExportOffer::default();
    // The items of one category follow each other.
    for i in &plan.items {
        match offer.kinds.last_mut() {
            Some(k) if k.category == i.category => k.bytes = k.bytes.saturating_add(i.bytes()),
            _ => offer.kinds.push(ExportKind {
                category: i.category,
                bytes: i.bytes(),
                entries: i.entries,
            }),
        }
    }
    // Single folders that the backup lacks are in the sentence of `Incomplete`.
    let whole = plan.left_out.iter().filter(|i| i.item == i.category.id());
    let stays = whole.filter_map(|i| match &i.outcome {
        Outcome::Skipped { reason } => Some((i.category, reason.clone())),
        _ => None,
    });
    offer.stays = stays.collect();
    Ok(offer)
}

/// Where `folder`, which may not be there yet, is or will be: links followed, `..` resolved.
fn real_path(folder: &Path) -> Result<PathBuf> {
    let mut real = PathBuf::new();
    for part in std::path::absolute(folder)?.components() {
        match part {
            Component::ParentDir => {
                real.pop();
            }
            part => real.push(part),
        }
        // `C:` alone means the current folder of that drive.
        if !matches!(part, Component::Prefix(_)) && real.exists() {
            real = fs::canonicalize(&real)?;
        }
    }
    Ok(real)
}

/// The disk of a folder. Two folders with the same one share its free space.
#[cfg(unix)]
fn disk_of(folder: &Path) -> Result<u64> {
    use std::os::unix::fs::MetadataExt;
    let real = real_path(folder)?;
    let there = real.ancestors().find(|f| f.exists());
    Ok(fs::metadata(there.unwrap_or(&real))?.dev())
}

/// The same on Windows: its drive, or its share on a network.
#[cfg(not(unix))]
fn disk_of(folder: &Path) -> Result<Option<std::ffi::OsString>> {
    let real = real_path(folder)?;
    let first = real.components().next();
    Ok(first.map(|drive| drive.as_os_str().to_ascii_lowercase()))
}

/// How much of the drive that `job` writes to is needed for a moment beside the files: messages
/// that phonehop did not back up pass through the state folder.
fn to_pass_through(job: &ExportJob, plan: &ExportPlan, backup: &AnyBackup) -> Result<u64> {
    let messages = plan.items.iter().filter(|i| i.folder.is_none());
    let bytes = messages.map(Planned::bytes).fold(0, u64::saturating_add);
    let passes = !backup.made_by_phonehop() && bytes > 0;
    if !passes || disk_of(&job.to)? != disk_of(job.journal.dir())? {
        return Ok(0);
    }
    Ok(bytes.saturating_add(STAGING_RESERVE_BYTES))
}

fn list(names: &[String]) -> String {
    let more = names.len().saturating_sub(NAMED);
    let mut text = names[..names.len() - more].join(", ");
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

/// Why an item failed or the export stopped, in words that say what to do. `unwritable`: what
/// `ExportDir::unwritable` says about the error.
fn reason(e: &Error, unwritable: bool) -> String {
    match unwritable {
        true => format!(
            "phonehop can no longer write into the folder of the export ({e}); check that its drive is still connected and not read-only, and that you may write there, then export again"
        ),
        false => e.to_string(),
    }
}

fn report(planned: &Planned, done: Exported) -> ItemReport {
    let has = match planned.folder {
        Some(_) => format!("{} file(s), {}", done.count, megabytes(done.bytes)),
        None => planned.category.entries(done.count),
    };
    let mut wrong = Vec::new();
    if !done.damaged.is_empty() {
        wrong.push(format!(
            "{} of {} part(s) of it in the backup are damaged ({})",
            done.damaged.len(),
            planned.parts.len(),
            list(&done.damaged)
        ));
    }
    if !done.failed.is_empty() {
        wrong.push(format!(
            "{} file(s) are too large for this drive ({})",
            done.failed.len(),
            list(&done.failed)
        ));
    }
    if !done.refused.is_empty() {
        wrong.push(format!(
            "{} file(s) have a name or a path that this drive does not take ({})",
            done.refused.len(),
            list(&done.refused)
        ));
    }
    if !done.unread.is_empty() {
        wrong.push(format!(
            "{} file(s) could not be read in the iPhone backup ({})",
            done.unread.len(),
            list(&done.unread)
        ));
    }
    ItemReport {
        item: planned.item.clone(),
        category: planned.category,
        outcome: match wrong.is_empty() {
            true => Outcome::Done { detail: has },
            false => Outcome::Failed {
                error: format!("{}; the rest was exported: {has}", wrong.join("; ")),
            },
        },
        warnings: done.warnings,
    }
}

struct Run<'s> {
    sink: &'s mut dyn EventSink,
    items: Vec<ItemReport>,
    notices: Vec<String>,
    /// Notices about files that are there.
    to_know: Vec<String>,
    stopped: Option<String>,
    stop: StopFlag,
}

impl Run<'_> {
    fn finish(&mut self, report: ItemReport) {
        self.sink.emit(&Event::ItemFinished {
            report: report.clone(),
        });
        self.items.push(report);
    }

    /// The README.txt says it, too: it stays with the files.
    fn notice(&mut self, message: String) {
        self.notices.push(message.clone());
        self.sink.emit(&Event::Notice { message });
    }

    /// The same about files that are there, which the README.txt does not list as missing.
    fn note(&mut self, message: String) {
        self.to_know.push(message.clone());
        self.sink.emit(&Event::Notice { message });
    }

    fn export(
        &mut self,
        planned: &Planned,
        out: &mut ExportDir,
        body: impl FnOnce(&mut ExportDir, &mut dyn FnMut(StepProgress)) -> Result<Exported>,
    ) {
        let (item, category) = (planned.item.as_str(), planned.category);
        if self.stop.is_set() {
            let why = Error::Stopped.to_string();
            self.stopped.get_or_insert(why);
        }
        if self.stopped.is_some() {
            return self.finish(ItemReport::not_reached(item, category));
        }
        let bytes_total = planned.shown_bytes();
        self.sink.emit(&Event::ItemStarted {
            item: item.into(),
            bytes_total,
        });
        let mut ticker = Ticker::new(item, bytes_total);
        let sink = &mut *self.sink;
        let result = body(&mut *out, &mut |step| ticker.tell(step, &mut *sink));
        ticker.end(&mut *self.sink);
        let done = match result {
            Ok(done) => report(planned, done),
            Err(e) => {
                let unwritable = out.unwritable(&e);
                let why = reason(&e, unwritable);
                if e.ends_job() || unwritable {
                    self.stopped = Some(why.clone());
                }
                ItemReport {
                    item: item.into(),
                    category,
                    outcome: Outcome::Failed { error: why },
                    warnings: Vec::new(),
                }
            }
        };
        self.finish(done);
    }
}

/// The names of the backup's contacts, also when nobody asked for the contacts; and whether all
/// could be read.
fn names_in(src: &dyn Parts, manifest: &Manifest) -> (Names, bool) {
    let mut series = manifest.series().into_iter();
    let contacts = series.find(|(name, _)| SeriesKind::parse(name) == SeriesKind::Contacts);
    let Some((_, planned)) = contacts else {
        return (Names::default(), true);
    };
    let names = src.get(&planned, &mut |_| {}).and_then(|got| {
        let names = Names::read(&src.reader(&got));
        src.done_with(&got);
        names
    });
    // Without names the pages are still worth having.
    names.unwrap_or((Names::default(), false))
}

/// Gives the new folder and what became of each item.
pub fn run_export(job: ExportJob, sink: &mut dyn EventSink) -> Result<(PathBuf, Report)> {
    let started_at = utc_iso(now_secs());
    let backup = AnyBackup::open(
        &job.backup,
        job.password.as_ref(),
        job.hidden_photos,
        &job.journal,
        &job.stop,
    )?;
    let src = backup.parts();
    let manifest = backup.manifest()?;
    let incomplete = backup.incomplete()?;
    let plan = ExportPlan::of(&manifest, job.only.as_deref(), &incomplete)?;
    let photo_notes = backup.photo_notes_for(job.only.as_deref());
    if plan.items.is_empty() {
        for message in photo_notes {
            sink.emit(&Event::Notice { message });
        }
        return Err(nothing_to_do("export", &plan.left_out));
    }
    // A new folder beside the files of another app changes none of them.
    let is_a_folder_of_its_own = backup.sms_backup().is_none();
    if is_a_folder_of_its_own && real_path(&job.to)?.starts_with(fs::canonicalize(backup.folder())?)
    {
        return Err(Error::Usage(format!(
            "{} is inside the backup, which must stay as it is; choose another folder",
            job.to.display()
        )));
    }
    ExportDir::make_parent(&job.to)?;
    let bytes = plan.items.iter().map(Planned::bytes);
    let needed = bytes.fold(EXPORT_RESERVE_BYTES, u64::saturating_add);
    let needed = needed.saturating_add(to_pass_through(&job, &plan, &backup)?);
    let available = (job.free_space)(&job.to)?;
    if needed > available {
        return Err(Error::NoSpace { needed, available });
    }
    let name = backup.name()?;
    let mut out = ExportDir::create(&job.to, &format!("{name}_export"))?;

    let mut run = Run {
        sink,
        items: Vec::new(),
        notices: Vec::new(),
        to_know: Vec::new(),
        stopped: None,
        stop: job.stop.clone(),
    };
    let device = manifest.source.display_name();
    let shown = plan.items.iter().map(Planned::shown_bytes);
    run.sink.emit(&Event::Started {
        job: "export".into(),
        device: device.clone(),
        items: plan.items.iter().map(|i| i.item.clone()).collect(),
        total_bytes: shown.fold(0, u64::saturating_add),
    });
    if let Some(sentence) = incomplete.sentence() {
        run.notice(sentence);
    }
    for note in photo_notes {
        run.notice(note);
    }
    if let Some(files) = backup.sms_backup() {
        let again = plan.items.iter().filter_map(|i| files.again(i.category));
        again.for_each(|note| run.note(note));
    }
    for report in plan.left_out {
        run.finish(report);
    }
    let mut names = Names::default();
    let with_names = [CategoryId::Calls, CategoryId::Messages];
    if plan.items.iter().any(|i| with_names.contains(&i.category)) {
        let (found, all_read) = match backup.sms_backup() {
            Some(files) => (files.names(), true),
            None => names_in(src, &manifest),
        };
        names = found;
        if !all_read {
            run.notice("The contacts in this backup are damaged, so some calls and messages show a number instead of a name.".into());
        }
    }
    let pages = Pages {
        zone: &job.zone,
        names: &names,
    };
    for planned in &plan.items {
        run.export(planned, &mut out, |out, step| match &planned.folder {
            Some(folder) => {
                let progress = &mut |n| step(StepProgress::Bytes(n));
                shared_storage::export(
                    &src.entries(&planned.parts),
                    planned.category,
                    folder,
                    out,
                    &job.zone,
                    progress,
                    &job.stop,
                )
            }
            None => {
                let got = src.get(&planned.parts, &mut |_| {})?;
                let count = &mut |done: u64| {
                    let total = planned.entries.max(done);
                    step(StepProgress::Count { done, total });
                };
                let series = src.reader(&got);
                let kind = planned.category;
                let done = phone_data::export::export(kind, &series, out, &pages, count, &job.stop);
                src.done_with(&got);
                let mut done = done?;
                done.warnings.extend(src.warnings());
                Ok(done)
            }
        });
    }
    if out.undated() > 0 {
        run.note(format!(
            "{} file(s) have today's date: this drive did not take theirs.",
            out.undated()
        ));
    }
    if !out.renamed().is_empty() {
        run.note(format!(
            "{} name(s) were changed, because this drive does not take them: {}.",
            out.renamed().len(),
            list(out.renamed())
        ));
    }
    // Last: an export without it is not finished.
    if run.stopped.is_none() {
        let text = readme::text(
            &name,
            match &backup {
                AnyBackup::Phonehop(_) => "a backup of an Android phone",
                AnyBackup::Iphone(_) => "a backup of an iPhone",
                AnyBackup::SmsBackup(_) => "files of SMS Backup & Restore",
            },
            &manifest,
            &job.zone,
            &out,
            &run.to_know,
            &run.notices,
            &run.items,
        );
        if let Err(e) = out.put("README.txt", None, &mut text.as_bytes()) {
            run.stopped = Some(reason(&e, out.unwritable(&e)));
        }
    }
    let report = Report {
        job: "export".into(),
        device,
        started_at,
        finished_at: utc_iso(now_secs()),
        stopped: run.stopped,
        items: run.items,
    };
    run.sink.emit(&Event::Finished {
        report: report.clone(),
        backup: None,
        export: Some(out.root().display().to_string()),
    });
    Ok((out.root().to_path_buf(), report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_that_are_not_there_yet_have_a_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let here = disk_of(tmp.path()).unwrap();
        assert_eq!(disk_of(&tmp.path().join("a/b/../c")).unwrap(), here);
        // Not on every computer another one, but on Macs and on Linux.
        #[cfg(unix)]
        assert_ne!(disk_of(Path::new("/dev")).unwrap(), here);
        #[cfg(windows)]
        assert_ne!(disk_of(Path::new(r"Q:\a")).unwrap(), here);
    }
}
