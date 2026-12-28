//! Phone → phone (spec §8.3). Photos, files and app media stream straight from the old phone
//! into the new one. Apps, app data, contacts, calls, calendar, messages, Wi-Fi and device IDs
//! pass through a small temporary folder, one series at a time, encrypted with a key that is
//! never written down, so that they go through exactly the restore code that a backup goes
//! through.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::category::app_data::{self, KeptSettings};
use crate::category::phone_data::count::picture_messages;
use crate::category::phone_data::{self, helper::Helper};
use crate::category::shared_storage::{AppMedia, Entries, PhoneFolder, PhoneSkips, list_app_media};
use crate::category::{apps, device_id, wifi};
use crate::device::Device;
use crate::device::packages::{self, PhoneApp};
use crate::engine::backup::{
    FolderPlan, clean_up, expected, media_left_out, plan_backup, plan_folders,
};
use crate::engine::job_run::{JobRun, ROOT_ONLY_NOW, megabytes, root_only_now};
use crate::engine::restore::parts::Parts;
use crate::engine::restore::{Folders, restore_steps};
use crate::engine::selection::{nothing_to_do, root_helps, select};
use crate::engine::{BackupJob, RestoreJob, RestorePlan, disk_free, run_backup, run_restore};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::{AppRecord, BackupDir, PartInfo, Password, SeriesKind, app_key};
use crate::journal::{Journal, phone_file_name};
use crate::model::capability::{not_readable, transfer_states};
use crate::model::category::{APP_MEDIA_DIR, CategoryId, not_copied};
use crate::model::event::{Event, EventSink, StepProgress};
use crate::model::phone::DeviceInfo;
use crate::model::report::{ItemReport, Outcome, Report};
use crate::model::source::Source;
use crate::stop::StopFlag;
use crate::time::now_secs;
use crate::{Error, Result, private};

/// Free space kept on the computer beside the largest series that passes through it.
pub const STAGING_RESERVE_BYTES: u64 = 100 * 1024 * 1024;

/// Room for one picture message on the computer. Android does not say their size beforehand.
const PICTURE_MESSAGE_BYTES: u64 = 300 * 1024;

pub struct TransferJob<'a> {
    pub source: &'a dyn Device,
    /// How the new phone is treated: the same choices as for a restore. Its `backup` is not
    /// used.
    pub target: RestoreJob<'a>,
    pub excludes: Vec<String>,
    /// Where apps and their data pass through the computer.
    pub staging: PathBuf,
    pub free_space: fn(&Path) -> Result<u64>,
}

impl<'a> TransferJob<'a> {
    pub fn new(source: &'a dyn Device, target: &'a dyn Device) -> Self {
        let staging = crate::state_dir::state_dir().join("transfer");
        TransferJob {
            source,
            target: RestoreJob::new(target, staging.clone()),
            excludes: Vec::new(),
            staging,
            free_space: disk_free,
        }
    }
}

/// What a transfer will do, worked out before anything changes on either phone.
#[derive(Debug)]
pub struct TransferPlan {
    /// The new phone's side, as for a restore. Its parts stand for what the old phone holds:
    /// one per series, whose size is what the old phone said.
    pub restore: RestorePlan,
    /// The folders of shared storage, with what the old phone's tar leaves out.
    pub folders: Vec<(String, PhoneSkips)>,
    /// The old phone's apps, by the key of their series.
    apps: BTreeMap<String, PhoneApp>,
    /// Exclude rules that leave out nothing.
    pub idle_rules: Vec<String>,
}

impl TransferPlan {
    pub fn is_empty(&self) -> bool {
        self.restore.is_empty()
    }

    /// The most that one series needs on the computer while it passes through: an app's, or the
    /// messages.
    pub fn largest_series(&self) -> u64 {
        let apps = self.restore.app_parts.values().flatten();
        let parts = apps.chain(self.restore.phone_data.values().flatten());
        parts.map(|p| p.uncompressed_bytes).max().unwrap_or(0)
    }

    /// Bytes that go to the new phone: photos, files and app media once, apps and their data
    /// twice (old phone → computer → new phone). Contacts, calls, events and messages are
    /// counted, not measured.
    pub fn bytes(&self) -> u64 {
        let media: u64 = self
            .restore
            .media
            .iter()
            .flat_map(|(_, p)| p)
            .map(|p| p.uncompressed_bytes)
            .sum();
        media
            + 2 * self
                .restore
                .app_parts
                .values()
                .flatten()
                .map(|p| p.uncompressed_bytes)
                .sum::<u64>()
    }
}

/// A part that stands for a series the old phone will be asked for.
fn from_phone(series: &str, category: CategoryId, bytes: u64) -> Vec<PartInfo> {
    vec![PartInfo {
        path: String::new(),
        series: series.to_string(),
        category,
        sha256: String::new(),
        bytes,
        entries: 0,
        uncompressed_bytes: bytes,
    }]
}

fn different_phones(source: &dyn Device, target: &dyn Device) -> Result<()> {
    if source.info().serial == target.info().serial {
        return Err(Error::Usage(
            "the old and the new phone are the same phone".into(),
        ));
    }
    Ok(())
}

/// Waits until both phones can be read, as a move does before it plans: a phone that is
/// locked, or still starting after a restart, would show too little. For what is planned
/// before the move (the preview, the question); it says the same and gives up the same way.
/// Gives the serials of the phones that do not say whether they are locked, so that phonehop
/// went by their storage: hand them to the jobs that follow (`lock_unclear`), which then go by
/// the storage at once instead of waiting the full time again.
pub fn wait_for_phones(
    source: &dyn Device,
    target: &dyn Device,
    only: Option<&[CategoryId]>,
    timeout: std::time::Duration,
    sink: &mut dyn EventSink,
) -> Result<Vec<String>> {
    different_phones(source, target)?;
    let mut run = JobRun::new("transfer", target, sink, timeout).with_peer(source);
    run.wait_for_ready_phone(false)?;
    if !run.waited() {
        return Ok(run.lock_unclear());
    }
    // The phones were looked at for root before the wait, and a root app answers only after
    // the unlock. What root on them now would add to `only` is not planned: the next run
    // sees it.
    let (old, new) = (source.info(), target.info());
    let now = |dev: &dyn Device| -> Result<DeviceInfo> {
        let info = dev.info();
        Ok(if root_only_now(dev)? {
            info.with_root()
        } else {
            info.clone()
        })
    };
    let (selected, _) = select(&transfer_states(old, new), only);
    let with_root = transfer_states(&now(source)?, &now(target)?);
    if root_helps(&with_root, only, &selected) {
        return Err(Error::PhoneNotReady(format!(
            "{ROOT_ONLY_NOW}. Nothing was copied."
        )));
    }
    Ok(run.lock_unclear())
}

/// Reads what the old phone has and what the new one takes; changes nothing on either.
pub fn plan_transfer(
    source: &dyn Device,
    target: &dyn Device,
    only: Option<&[CategoryId]>,
    named: Option<&[String]>,
    excludes: &[String],
) -> Result<TransferPlan> {
    different_phones(source, target)?;
    let mut states = transfer_states(source.info(), target.info());
    let (mut selected, mut skipped) = select(&states, only);
    let mut media = AppMedia::default();
    let mut refused = false;
    if selected.contains(&CategoryId::AppMedia) {
        match list_app_media(source) {
            Ok(Some(found)) => media = found,
            Err(e @ Error::Command { .. }) => media.unseen = Some(e.to_string()),
            Err(e) => return Err(e),
            Ok(None) => {
                refused = true;
                not_readable(&mut states, CategoryId::AppMedia);
                (selected, skipped) = select(&states, only);
            }
        }
    }
    let unclear = refused || media.unseen.is_some();
    let found = plan_backup(source, &selected, named, &media.folders, unclear)?;
    if selected.contains(&CategoryId::AppMedia) {
        skipped.extend(media_left_out(only, named, &media));
    }
    let mut media_folders = media.folders;
    if let Some(named) = named {
        media_folders.retain(|f| {
            let folder = |app: &String| format!("{APP_MEDIA_DIR}/{app}") == f.name;
            named.iter().any(folder)
        });
    }
    let FolderPlan {
        folders,
        idle_rules,
        excluded,
    } = plan_folders(source, &selected, &media_folders, excludes)?;
    skipped.extend(excluded);

    let mut records: Vec<AppRecord> = Vec::new();
    let mut app_parts = BTreeMap::new();
    let mut apps = BTreeMap::new();
    let mut rejected: Vec<ItemReport> = Vec::new();
    let need_records = found.with_apks || found.with_permissions || found.with_data;
    for (index, app) in found.apps.iter().enumerate().filter(|_| need_records) {
        let pkg = app.package();
        let details = match packages::package_details(source, pkg) {
            Ok(d) => d,
            Err(e @ Error::DeviceGone(_)) => return Err(e),
            Err(e) => {
                for (item, c) in found.items_of(pkg) {
                    rejected.push(ItemReport::failed(&item, c, &e));
                }
                continue;
            }
        };
        // Numbers, as in an encrypted backup: the temporary folder names no app.
        let mut rec = apps::record_for(app, &details, app_key(pkg, index, true));
        if found.with_permissions {
            rec.permissions = crate::category::permissions::recorded(&details);
        }
        if found.with_apks {
            let parts = from_phone(&rec.apk_series(), CategoryId::Apps, rec.apk_bytes);
            app_parts.insert(rec.apk_series(), parts);
        }
        if found.with_data {
            rec.data_bytes = found.data_bytes.get(pkg).copied().unwrap_or(0);
            let parts = from_phone(&rec.data_series(), CategoryId::AppData, rec.data_bytes);
            app_parts.insert(rec.data_series(), parts);
        }
        apps.insert(rec.key.clone(), app.clone());
        records.push(rec);
    }
    let counts = expected(source, &selected)?;
    let mut pictures = 0;
    let mut phone_data = BTreeMap::new();
    for kind in CategoryId::PHONE_DATA {
        if !selected.contains(&kind) {
            continue;
        }
        if kind == CategoryId::Messages {
            pictures = picture_messages(source)?;
        }
        let bytes = match kind {
            CategoryId::Messages => pictures.saturating_mul(PICTURE_MESSAGE_BYTES),
            _ => 0,
        };
        phone_data.insert(kind, from_phone(kind.id(), kind, bytes));
    }
    // Device IDs alone need the packages only.
    let packages: Vec<String> = found.apps.iter().map(|a| a.package().to_string()).collect();
    let mut restore = RestorePlan {
        states,
        root_helps: false,
        apps: records,
        media: Vec::new(),
        wifi: Vec::new(),
        deviceid: Vec::new(),
        phone_data,
        counts,
        picture_messages: pictures,
        app_parts,
        unknown: Vec::new(),
        rejected,
        selected,
        skipped,
    };
    let mut skips = Vec::new();
    for (top, phone_skips) in folders {
        let series = SeriesKind::of_folder(&top.name).series();
        let parts = from_phone(&series, top.category, top.bytes);
        restore.media.push((series.clone(), parts));
        skips.push((series, phone_skips));
    }
    if restore.wants(CategoryId::Wifi) {
        restore.wifi = from_phone("wifi", CategoryId::Wifi, 0);
    }
    if restore.wants(CategoryId::DeviceId) && !packages.is_empty() {
        restore.deviceid = from_phone("deviceid", CategoryId::DeviceId, 0);
        let all = found
            .apps
            .iter()
            .map(|a| (a.package().to_string(), a.clone()));
        apps.extend(all.filter(|_| !need_records));
    }
    Ok(TransferPlan {
        restore,
        folders: skips,
        apps,
        idle_rules,
    })
}

/// The temporary folder of the old phone with this serial, in `staging`: named as its lock,
/// so it is used by one move at a time.
pub(crate) fn staging_folder(staging: &Path, serial: &str) -> PathBuf {
    staging.join(phone_file_name(serial))
}

/// The old phone as the source of a restore's parts. Each series is read into a temporary
/// folder when the restore needs it, and deleted right after.
struct Staged<'a> {
    source: &'a dyn Device,
    journal: &'a Journal,
    dir: BackupDir,
    /// Removed at the end, whatever happens.
    folder: PathBuf,
    plan: &'a TransferPlan,
    excludes: &'a [String],
    stop: StopFlag,
    warnings: RefCell<Vec<String>>,
    /// Reads the old phone's contacts, calls, calendar and messages.
    helper: Helper<'a>,
    /// The old phone's keyboard and accessibility settings, noted before its first app is
    /// stopped to copy its data.
    kept: RefCell<Option<KeptSettings>>,
    /// Apps of the old phone that were stopped.
    stopped: RefCell<BTreeSet<String>>,
}

impl<'a> Staged<'a> {
    fn create(job: &'a TransferJob<'_>, plan: &'a TransferPlan) -> Result<Self> {
        let source = job.source;
        let folder = staging_folder(&job.staging, &source.info().serial);
        std::fs::create_dir_all(&job.staging)?;
        private::create_dir(&folder)?;
        // A random key, in memory only: what a crash leaves behind cannot be read. It is
        // strong by itself, so little stretching is needed.
        let identity = age::x25519::Identity::generate().to_string();
        let key = Password::new(age::secrecy::ExposeSecret::expose_secret(&identity));
        let dir =
            BackupDir::create(&folder, source.info(), now_secs(), Some(key))?.with_work_factor(10);
        Ok(Staged {
            source,
            journal: &job.target.journal,
            dir,
            folder,
            plan,
            excludes: &job.excludes,
            stop: job.target.stop.clone(),
            warnings: RefCell::default(),
            helper: Helper::new(source, &job.target.journal),
            kept: RefCell::default(),
            stopped: RefCell::default(),
        })
    }

    fn app(&self, key: &str) -> Result<&PhoneApp> {
        let app = self.plan.apps.get(key);
        app.ok_or_else(|| Error::Format(format!("app {key} is not in the transfer")))
    }

    fn warn(&self, warnings: impl IntoIterator<Item = String>) {
        self.warnings.borrow_mut().extend(warnings);
    }

    fn read(
        &self,
        series: &str,
        w: &mut PartSeriesWriter,
        told: &mut dyn FnMut(StepProgress),
    ) -> Result<()> {
        let source = self.source;
        let mut bytes = |n| told(StepProgress::Bytes(n));
        match SeriesKind::parse(series) {
            SeriesKind::AppApk { key } => {
                let app = self.app(&key)?;
                // The store may have updated the app since the plan: then its files moved.
                let Some(now) = packages::apk_files(source, app.package())? else {
                    return Err(Error::Phone(
                        "the app was removed from the old phone during the move".into(),
                    ));
                };
                let now = PhoneApp {
                    listed: app.listed.clone(),
                    apks: now.apks,
                    unseen: now.unseen,
                };
                if now.apk_names() != app.apk_names() {
                    return Err(Error::Phone(
                        "the app was updated on the old phone during the move: move it again"
                            .into(),
                    ));
                }
                let stats = apps::backup(source, &now, w, &mut bytes)?;
                self.warn(stats.warnings);
            }
            SeriesKind::AppData { key } => {
                let package = self.app(&key)?.package().to_string();
                self.keep_settings();
                self.stopped.borrow_mut().insert(package.clone());
                let stats = app_data::backup(source, &package, w, &mut bytes)?;
                self.warn(stats.warnings);
            }
            SeriesKind::Wifi => {
                let b = wifi::backup(source, w)?;
                self.warn(b.skipped.iter().map(|s| format!("not moved: {s}")));
            }
            SeriesKind::DeviceId => {
                let apps = self.plan.apps.values();
                let packages: Vec<String> = apps.map(|a| a.package().to_string()).collect();
                device_id::backup(source, &packages, w)?;
            }
            kind @ (SeriesKind::Contacts
            | SeriesKind::Calls
            | SeriesKind::Calendar
            | SeriesKind::Messages) => {
                let kind = kind.category().expect("each of them has one");
                w.stops_on(self.stop.clone());
                let total = self.plan.restore.counts.get(&kind).copied().unwrap_or(0);
                let copied = phone_data::backup(kind, &self.helper, w, &mut |done| {
                    let total = total.max(done);
                    told(StepProgress::Count { done, total });
                })?;
                self.warn(copied.warnings);
            }
            _ => return Err(Error::Format(format!("{series} is not read into parts"))),
        }
        Ok(())
    }

    /// Notes the old phone's settings once, before Android switches some off.
    fn keep_settings(&self) {
        if self.kept.borrow().is_some() {
            return;
        }
        let mut kept = KeptSettings::default();
        if let Err(e) = app_data::keep_settings(self.source, self.journal, &mut kept) {
            self.warn([format!(
                "the old phone's keyboard and accessibility settings could not be noted, so they are not put back if stopping an app changes them: {e}"
            )]);
        }
        *self.kept.borrow_mut() = Some(kept);
    }

    /// Takes phonehop's helper off the old phone, puts its settings back, and says which of its
    /// apps were stopped.
    fn finish(&self, run: &mut JobRun) {
        clean_up(run, &self.helper);
        if let Some(kept) = self.kept.borrow().as_ref() {
            let put = run.retry("", || app_data::put_back(self.source, self.journal, kept));
            if let Err(e) = put {
                run.notice(format!(
                    "the old phone's keyboard and accessibility settings could not be put back: {e}; the next phonehop run does it"
                ));
            }
        }
        match self.stopped.borrow().len() {
            0 => {}
            1 => run.notice("Android stopped 1 app on the old phone to copy its data. It gets no alarms or messages there until you open it once.".into()),
            n => run.notice(format!(
                "Android stopped {n} apps on the old phone to copy their data. They get no alarms or messages there until you open them once."
            )),
        }
    }
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        // Nothing of it may stay: it only ever held what passed through.
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Parts for Staged<'_> {
    fn get(
        &self,
        planned: &[PartInfo],
        progress: &mut dyn FnMut(StepProgress),
    ) -> Result<Vec<PartInfo>> {
        let Some(first) = planned.first() else {
            return Ok(Vec::new());
        };
        self.warnings.borrow_mut().clear(); // an earlier try's
        // Level 1: the parts live for seconds, and APKs are compressed already.
        let spec = self
            .dir
            .part_spec(&first.series, first.category, 1, DEFAULT_SPLIT_BYTES);
        let mut w = PartSeriesWriter::new(spec).written_from(Source::OldPhone);
        match self.read(&first.series, &mut w, progress) {
            Ok(()) => w.finish(),
            Err(e) => {
                w.abort();
                Err(e)
            }
        }
    }
    fn reader<'b>(&'b self, parts: &'b [PartInfo]) -> SeriesReader<'b> {
        self.dir.series(parts).read_from(Source::OldPhone)
    }
    fn done_with(&self, parts: &[PartInfo]) {
        for p in parts {
            let _ = std::fs::remove_file(self.dir.root().join(&p.path));
        }
    }
    fn warnings(&self) -> Vec<String> {
        self.warnings.take()
    }
    fn passes(&self) -> u64 {
        2
    }
    fn entries<'b>(&'b self, planned: &'b [PartInfo]) -> Entries<'b> {
        let series = planned.first().map_or("", |p| p.series.as_str());
        let (_, skips) = self
            .plan
            .folders
            .iter()
            .find(|(s, _)| s == series)
            .expect("every folder of the plan has its skips");
        Entries::Phone(PhoneFolder {
            source: self.source,
            folder: SeriesKind::parse(series).folder().unwrap_or_default(),
            excludes: self.excludes,
            skips,
        })
    }
    fn source(&self) -> Source {
        Source::OldPhone
    }
}

/// The messages pass through this computer. Without room for them, they are taken out of the plan,
/// and everything else moves.
fn messages_without_room(
    job: &TransferJob<'_>,
    plan: &mut TransferPlan,
) -> Result<Option<ItemReport>> {
    let kind = CategoryId::Messages;
    let parts = plan.restore.phone_data.get(&kind).into_iter().flatten();
    let bytes: u64 = parts.map(|p| p.uncompressed_bytes).sum();
    if bytes == 0 {
        return Ok(None);
    }
    std::fs::create_dir_all(&job.staging)?;
    let needed = bytes.saturating_add(STAGING_RESERVE_BYTES);
    let here = (job.free_space)(&job.staging)?;
    if needed <= here {
        return Ok(None);
    }
    plan.restore.phone_data.remove(&kind);
    let error = format!(
        "this computer needs {} free in {} for the messages to pass through, and has {}. Make room, then run the same move again",
        megabytes(needed),
        job.staging.display(),
        megabytes(here)
    );
    Ok(Some(ItemReport {
        item: kind.id().into(),
        category: kind,
        outcome: Outcome::Failed { error },
        warnings: Vec::new(),
    }))
}

pub fn run_transfer(job: TransferJob<'_>, sink: &mut dyn EventSink) -> Result<Report> {
    let (source, target) = (job.source, job.target.device);
    different_phones(source, target)?;
    let restore = &job.target;
    let journal = &restore.journal;
    let mut run = JobRun::new("transfer", target, &mut *sink, restore.reconnect_timeout)
        .with_peer(source)
        .with_stop(restore.stop.clone())
        .going_by_storage(&restore.lock_unclear);
    let _old = journal.lock_phone_for_job(&source.info().serial)?;
    let _new = journal.lock_phone_for_job(&target.info().serial)?;
    run.recover(journal)?;
    // Left by a run that was killed: it cannot be read, but it goes at once. This phone's
    // lock is held, so nobody uses it.
    let left = staging_folder(&job.staging, &source.info().serial);
    if left.exists() {
        std::fs::remove_dir_all(&left)?;
    }
    let (only, named) = (restore.only.as_deref(), restore.apps.as_deref());
    let mut plan = run.retry("", || {
        plan_transfer(source, target, only, named, &job.excludes)
    })?;
    let mut left_out = plan.restore.skipped.clone();
    left_out.extend(plan.restore.rejected.iter().cloned());
    left_out.extend(messages_without_room(&job, &mut plan)?);
    let plan = plan;
    let agreed = |c: &CategoryId| match c {
        CategoryId::AppData => restore.replaces_app_data(),
        CategoryId::DeviceId => restore.restarts_for_device_ids(),
        _ => true,
    };
    let items = plan.restore.items();
    run.works_on(items.iter().map(|(_, c)| *c).filter(agreed));
    run.wait_for_ready_phone(false)?;
    if plan.is_empty() {
        return Err(nothing_to_do("move", &left_out));
    }
    // The restore log of earlier moves between the same phones names the old one.
    let backup_id = format!("transfer|{}", source.info().serial);
    let folders = run.retry("", || {
        Folders::check(
            target,
            &plan.restore,
            restore.space_reserve,
            journal,
            &backup_id,
        )
    })?;
    let largest = plan.largest_series();
    if largest > 0 {
        std::fs::create_dir_all(&job.staging)?;
        let needed = largest.saturating_add(STAGING_RESERVE_BYTES);
        let here = (job.free_space)(&job.staging)?;
        if needed > here {
            return Err(Error::File {
                path: job.staging.clone(),
                problem: format!(
                    "this computer needs {} free here for the largest app to pass through, and has {}",
                    megabytes(needed),
                    megabytes(here)
                ),
            });
        }
    }
    let staged = Staged::create(&job, &plan)?;
    let total = folders.bytes()
        + 2 * {
            let apps = plan.restore.apps.iter();
            let data = |a: &&AppRecord| {
                agreed(&CategoryId::AppData)
                    && plan.restore.app_parts.contains_key(&a.data_series())
            };
            let apks = |a: &&AppRecord| plan.restore.app_parts.contains_key(&a.apk_series());
            apps.map(|a| u64::from(apks(&a)) * a.apk_bytes + u64::from(data(&a)) * a.data_bytes)
                .sum::<u64>()
        };
    run.announce(items.into_iter().map(|(i, _)| i).collect(), total, left_out);
    for rule in &plan.idle_rules {
        run.notice(format!("the exclude rule `{rule}` left nothing out"));
    }
    restore_steps(
        &mut run,
        &staged,
        restore,
        &plan.restore,
        &folders,
        backup_id,
    );
    staged.finish(&mut run);
    drop(staged);
    let data_moved = plan.restore.data_apps() > 0 && restore.replaces_app_data();
    if data_moved {
        run.notice("Don't use the moved apps on both phones: chat apps and others with logins can break when two copies are in use.".into());
    }
    run.notice(not_copied());
    let report = run.into_report();
    sink.emit(&Event::Finished {
        report: report.clone(),
        backup: None,
        export: None,
    });
    Ok(report)
}

/// `--keep-copy`: a normal backup of the old phone, then a restore of it to the new one. Two
/// jobs with their own events; the restore starts only when the backup ran to its end.
/// Returns the backup's folder and the reports of the jobs that ran.
pub fn run_transfer_with_copy<'a>(
    backup: BackupJob<'_>,
    target: &'a dyn Device,
    restore: impl FnOnce(PathBuf) -> RestoreJob<'a>,
    sink: &mut dyn EventSink,
) -> Result<(PathBuf, Vec<Report>)> {
    different_phones(backup.device, target)?;
    let (dir, first) = run_backup(backup, sink)?;
    if first.stopped.is_some() {
        return Ok((dir, vec![first]));
    }
    let second = run_restore(restore(dir.clone()), sink)?;
    Ok((dir, vec![first, second]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{app_phone, rooted_target};

    /// What passes through the computer was read from the old phone: the restore steps that
    /// read it as parts (app data, the APKs of an app) name the old phone, not a backup.
    #[test]
    fn what_passes_through_is_named_as_the_old_phones() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (app_phone().with_serial("OLD01"), rooted_target());
        let mut job = TransferJob::new(&old, &new);
        job.staging = tmp.path().join("staging");
        job.target.journal = Journal::new(tmp.path().join(".state"));
        let plan = plan_transfer(&old, &new, None, None, &[]).unwrap();
        let staged = Staged::create(&job, &plan).unwrap();
        assert_eq!(staged.source(), Source::OldPhone);
        assert_eq!(staged.reader(&[]).source(), Source::OldPhone);
    }
}
