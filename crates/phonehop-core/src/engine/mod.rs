//! Jobs: plan → run → events → report. Faces only build jobs and render events.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::category::shared_storage::{self, Conflict, PhoneSkips, TopEntry};
use crate::device::Device;
use crate::device::storage::{RESTORE_RESERVE_BYTES, free_space, free_space_if_told};
use crate::format::header::FORMAT_VERSION;
use crate::format::manifest::{AppRecord, BackupOptions, CategoryRecord, Manifest};
use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::series::SeriesKind;
use crate::format::{BackupDir, PartInfo, Password};
use crate::journal::{self, Change, Journal, RestoreLog};
use crate::model::capability::{
    Availability, CategoryState, Reason, backup_states, restore_states,
};
use crate::model::category::CategoryId;
use crate::model::event::InstallStep;
use crate::model::package_name::valid_package;
use crate::model::phone::DeviceInfo;
use crate::model::report::{failed, not_reached};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

mod apps;
mod system;

pub use crate::model::event::{Event, EventSink};
pub use crate::model::report::{ItemReport, Outcome, Report};

pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
pub const PROGRESS_STEP: u64 = 1024 * 1024;

pub fn disk_free(path: &Path) -> Result<u64> {
    Ok(fs4::available_space(path)?)
}

pub(crate) fn is_fatal(e: &Error) -> bool {
    matches!(
        e,
        Error::WrongPassword | Error::NoSpace { .. } | Error::DeviceGone(_)
    ) || matches!(e, Error::Io(io) if io.kind() == std::io::ErrorKind::StorageFull)
}

pub(crate) fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

pub(crate) fn device_label(info: &DeviceInfo) -> String {
    format!("{} ({})", info.display_name(), info.serial)
}

fn count_files(n: u64) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

/// One warning per file a broken stream may have left cut short on the phone. Pipe and adb
/// buffers mean the cut can also be in a file written just before.
fn cut_short(files: &BTreeSet<String>) -> impl Iterator<Item = String> + '_ {
    files.iter().map(|p| {
        format!(
            "{p} may be cut short on the phone (so may a file written just before it): delete it there and run the restore again"
        )
    })
}

/// A failed restore item, naming the files that may be cut short.
fn failed_with_cut(
    item: &str,
    category: CategoryId,
    e: &Error,
    cut: &BTreeSet<String>,
) -> ItemReport {
    let mut r = failed(item, category, e);
    r.warnings.extend(cut_short(cut));
    r
}

/// Requested categories split into runnable ones and skipped items (with reasons).
/// `only = None` means every category that is not "coming later" and not missing from the backup.
pub fn select(
    states: &[CategoryState],
    only: Option<&[CategoryId]>,
) -> (Vec<CategoryId>, Vec<ItemReport>) {
    let requested: Vec<CategoryId> = match only {
        Some(v) => v.to_vec(),
        None => states
            .iter()
            .filter(|s| {
                !matches!(
                    s.availability,
                    Availability::Locked(Reason::NotYetSupported) | Availability::NotInBackup(_)
                )
            })
            .filter(|s| s.category.default_selected())
            .map(|s| s.category)
            .collect(),
    };
    let mut selected = Vec::new();
    let mut skipped = Vec::new();
    for c in requested {
        let a = states
            .iter()
            .find(|s| s.category == c)
            .map(|s| s.availability)
            .unwrap_or(Availability::Available);
        match a.reason() {
            None => selected.push(c),
            Some(r) => skipped.push(ItemReport {
                item: c.id().into(),
                category: c,
                outcome: Outcome::Skipped {
                    reason: r.message().into(),
                },
                warnings: vec![],
            }),
        }
    }
    (selected, skipped)
}

pub(crate) fn nothing_to_do(verb: &str, skipped: &[ItemReport]) -> Error {
    let why: Vec<String> = skipped
        .iter()
        .map(|i| match &i.outcome {
            Outcome::Skipped { reason } => format!("{}: {reason}", i.item),
            Outcome::Failed { error } => format!("{}: {error}", i.item),
            Outcome::Done { .. } => i.item.clone(),
        })
        .collect();
    Error::Usage(format!("Nothing to {verb}. {}", why.join("; ")))
}

pub struct BackupJob<'a> {
    pub device: &'a dyn Device,
    pub dest_parent: PathBuf,
    pub only: Option<Vec<CategoryId>>,
    /// Packages to back up (None: every third-party app).
    pub apps: Option<Vec<String>>,
    pub excludes: Vec<String>,
    pub level: i32,
    pub password: Option<Password>,
    pub split_bytes: u64,
    pub work_factor: Option<u8>,
    pub now: u64,
    pub reconnect_timeout: Duration,
    pub free_space: fn(&Path) -> Result<u64>,
    pub journal: Journal,
}

impl<'a> BackupJob<'a> {
    pub fn new(device: &'a dyn Device, dest_parent: PathBuf) -> Self {
        BackupJob {
            device,
            dest_parent,
            only: None,
            apps: None,
            excludes: Vec::new(),
            level: 3,
            password: None,
            split_bytes: DEFAULT_SPLIT_BYTES,
            work_factor: None,
            now: now_secs(),
            reconnect_timeout: RECONNECT_TIMEOUT,
            free_space: disk_free,
            journal: Journal::in_state_dir(),
        }
    }
}

fn item_name(top: &TopEntry) -> String {
    format!("{}:{}", top.category.id(), top.name)
}

/// What the steps of one job share.
pub(crate) struct Ctx<'a, 's> {
    pub dev: &'a dyn Device,
    pub sink: &'s mut dyn EventSink,
    pub items: Vec<ItemReport>,
    pub stopped: Option<String>,
    pub reconnect_timeout: Duration,
}

impl Ctx<'_, '_> {
    pub fn finish(&mut self, report: ItemReport) {
        self.sink.emit(&Event::ItemFinished {
            report: report.clone(),
        });
        self.items.push(report);
    }

    pub fn started(&mut self, item: &str, bytes_total: u64) {
        self.sink.emit(&Event::ItemStarted {
            item: item.to_string(),
            bytes_total,
        });
    }

    pub fn notice(&mut self, message: String) {
        self.sink.emit(&Event::Notice { message });
    }

    pub fn skipped(&mut self, item: &str, category: CategoryId, reason: String) {
        self.finish(ItemReport {
            item: item.to_string(),
            category,
            outcome: Outcome::Skipped { reason },
            warnings: Vec::new(),
        });
    }

    pub fn done(
        &mut self,
        item: &str,
        category: CategoryId,
        detail: String,
        warnings: Vec<String>,
    ) {
        self.finish(ItemReport {
            item: item.to_string(),
            category,
            outcome: Outcome::Done { detail },
            warnings,
        });
    }

    pub fn fail(&mut self, item: &str, category: CategoryId, e: &Error) {
        self.fail_with(item, category, e, Vec::new());
    }

    pub fn fail_with(
        &mut self,
        item: &str,
        category: CategoryId,
        e: &Error,
        warnings: Vec<String>,
    ) {
        if is_fatal(e) {
            self.stopped = Some(e.to_string());
        }
        self.finish(ItemReport {
            warnings,
            ..failed(item, category, e)
        });
    }

    /// Once the job has stopped, every later item is reported as not reached.
    pub fn stopped_before(&mut self, item: &str, category: CategoryId) -> bool {
        if self.stopped.is_none() {
            return false;
        }
        self.finish(not_reached(item, category));
        true
    }
}

/// One part series of a backup.
pub(crate) struct SeriesSpec<'a> {
    pub series: &'a str,
    pub category: CategoryId,
    pub level: i32,
    pub split_bytes: u64,
    pub item: &'a str,
    pub bytes_total: u64,
}

/// Runs one step, retrying it once from its start after a disconnect (spec §10).
pub(crate) fn with_retry<T>(
    ctx: &mut Ctx<'_, '_>,
    item: &str,
    bytes_total: u64,
    mut body: impl FnMut(&mut dyn FnMut(u64)) -> Result<T>,
) -> Result<T> {
    with_retry_steps(ctx, item, bytes_total, |step| {
        body(&mut |n| step(InstallStep::Bytes(n)))
    })
}

/// `with_retry` for a step that may also wait for the user; said once, retry included.
pub(crate) fn with_retry_steps<T>(
    ctx: &mut Ctx<'_, '_>,
    item: &str,
    bytes_total: u64,
    mut body: impl FnMut(&mut dyn FnMut(InstallStep)) -> Result<T>,
) -> Result<T> {
    let mut retried = false;
    let mut said_waiting = false;
    loop {
        let (mut done, mut shown) = (0u64, 0u64);
        let result = {
            let sink = &mut *ctx.sink;
            body(&mut |step| {
                let n = match step {
                    InstallStep::Bytes(n) => n,
                    InstallStep::Waiting(reason) => {
                        if !std::mem::replace(&mut said_waiting, true) {
                            sink.emit(&Event::Waiting { reason });
                        }
                        return;
                    }
                };
                done += n;
                if done - shown >= PROGRESS_STEP {
                    shown = done;
                    sink.emit(&Event::Progress {
                        item: item.to_string(),
                        bytes_done: done,
                        bytes_total,
                    });
                }
            })
        };
        if done > shown {
            ctx.sink.emit(&Event::Progress {
                item: item.to_string(),
                bytes_done: done,
                bytes_total,
            });
        }
        match result {
            Err(Error::DeviceGone(serial)) if !retried => {
                retried = true;
                ctx.sink.emit(&Event::Waiting {
                    reason: format!(
                        "Phone {serial} disconnected. Plug it back in; waiting up to {} seconds.",
                        ctx.reconnect_timeout.as_secs()
                    ),
                });
                ctx.dev.wait_until_back(ctx.reconnect_timeout)?;
            }
            other => return other,
        }
    }
}

/// Writes one part series; a failed attempt leaves no parts behind.
pub(crate) fn write_series<T>(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    spec: SeriesSpec<'_>,
    mut body: impl FnMut(&mut PartSeriesWriter, &mut dyn FnMut(u64)) -> Result<T>,
) -> Result<(T, Vec<PartInfo>)> {
    with_retry(ctx, spec.item, spec.bytes_total, |progress| {
        let mut w = PartSeriesWriter::new(dir.part_spec(
            spec.series,
            spec.category,
            spec.level,
            spec.split_bytes,
        ));
        match body(&mut w, progress) {
            Ok(v) => w.finish().map(|parts| (v, parts)),
            Err(e) => {
                w.abort();
                Err(e)
            }
        }
    })
}

pub fn run_backup(job: BackupJob<'_>, sink: &mut dyn EventSink) -> Result<(PathBuf, Report)> {
    let dev = job.device;
    let info = dev.info().clone();
    let started_at = utc_iso(now_secs());
    let _phone = job.journal.lock_phone_for_job(&info.serial)?;
    for message in journal::recover(dev, &job.journal)? {
        sink.emit(&Event::Notice { message });
    }
    let states = backup_states(&info, job.password.is_some());
    let (selected, mut items) = select(&states, job.only.as_deref());
    if selected.is_empty() {
        return Err(nothing_to_do("back up", &items));
    }
    let wants_media = selected
        .iter()
        .any(|c| matches!(c, CategoryId::Photos | CategoryId::Files));
    let mut tops: Vec<(TopEntry, PhoneSkips)> = Vec::new();
    if wants_media {
        for mut top in shared_storage::scan(dev)? {
            if !selected.contains(&top.category) {
                continue;
            }
            if shared_storage::excludes_all_below(&top.name, &job.excludes) {
                items.push(ItemReport {
                    item: item_name(&top),
                    category: top.category,
                    outcome: Outcome::Skipped {
                        reason: "left out by the exclude rules".into(),
                    },
                    warnings: vec![],
                });
                continue;
            }
            let (bytes, skips) = shared_storage::plan_excludes(dev, &top, &job.excludes)?;
            top.bytes = bytes;
            tops.push((top, skips));
        }
    }
    let app_plan = apps::plan_backup(dev, &selected, job.apps.as_deref())?;
    let total: u64 = tops.iter().map(|(t, _)| t.bytes).sum::<u64>() + app_plan.bytes();
    std::fs::create_dir_all(&job.dest_parent)?;
    let free = (job.free_space)(&job.dest_parent)?;
    if free < total {
        return Err(Error::NoSpace {
            needed: total,
            available: free,
        });
    }
    let mut dir = BackupDir::create(&job.dest_parent, &info, job.now, job.password.clone())?;
    if let Some(wf) = job.work_factor {
        dir = dir.with_work_factor(wf);
    }
    sink.emit(&Event::Started {
        job: "backup".into(),
        device: device_label(&info),
        items: tops
            .iter()
            .map(|(t, _)| item_name(t))
            .chain(app_plan.item_names())
            .chain(system::item_names(&selected))
            .collect(),
        total_bytes: total,
    });
    for it in &items {
        sink.emit(&Event::ItemFinished { report: it.clone() });
    }

    let mut parts: Vec<PartInfo> = Vec::new();
    let mut stopped: Option<String> = None;
    for (top, skips) in &tops {
        let item = item_name(top);
        if stopped.is_some() {
            items.push(not_reached(&item, top.category));
            continue;
        }
        sink.emit(&Event::ItemStarted {
            item: item.clone(),
            bytes_total: top.bytes,
        });
        let series = format!("media/{}", top.name);
        let mut retried = false;
        let report = loop {
            let mut writer = PartSeriesWriter::new(dir.part_spec(
                &series,
                top.category,
                job.level,
                job.split_bytes,
            ));
            let (mut done, mut shown) = (0u64, 0u64);
            let result = shared_storage::backup_series(
                dev,
                top,
                &mut writer,
                &job.excludes,
                skips,
                &mut |n| {
                    done += n;
                    if done - shown >= PROGRESS_STEP {
                        shown = done;
                        sink.emit(&Event::Progress {
                            item: item.clone(),
                            bytes_done: done,
                            bytes_total: top.bytes,
                        });
                    }
                },
            );
            if done > shown {
                sink.emit(&Event::Progress {
                    item: item.clone(),
                    bytes_done: done,
                    bytes_total: top.bytes,
                });
            }
            match result {
                Ok(stats) => match writer.finish() {
                    Ok(p) => {
                        parts.extend(p);
                        let mut detail = format!("{} files, {}", stats.files, mb(stats.bytes));
                        if stats.excluded > 0 {
                            detail.push_str(&format!(
                                ", {} skipped by exclude rules",
                                stats.excluded
                            ));
                        }
                        break ItemReport {
                            item: item.clone(),
                            category: top.category,
                            outcome: Outcome::Done { detail },
                            warnings: stats.warnings,
                        };
                    }
                    Err(e) => {
                        if is_fatal(&e) {
                            stopped = Some(e.to_string());
                        }
                        break failed(&item, top.category, &e);
                    }
                },
                Err(Error::DeviceGone(serial)) if !retried => {
                    writer.abort();
                    retried = true;
                    sink.emit(&Event::Waiting {
                        reason: format!(
                            "Phone {serial} disconnected. Plug it back in; waiting up to {} seconds.",
                            job.reconnect_timeout.as_secs()
                        ),
                    });
                    if let Err(e) = dev.wait_until_back(job.reconnect_timeout) {
                        stopped = Some(e.to_string());
                        break failed(&item, top.category, &e);
                    }
                }
                Err(e) => {
                    writer.abort();
                    if is_fatal(&e) {
                        stopped = Some(e.to_string());
                    }
                    break failed(&item, top.category, &e);
                }
            }
        };
        sink.emit(&Event::ItemFinished {
            report: report.clone(),
        });
        items.push(report);
    }

    // Apps, then Wi-Fi and device ID (spec §8.1 step 6).
    let mut ctx = Ctx {
        dev,
        sink: &mut *sink,
        items,
        stopped,
        reconnect_timeout: job.reconnect_timeout,
    };
    let records = apps::backup_apps(&mut ctx, &dir, &job, &app_plan, &mut parts);
    system::backup_system(&mut ctx, &dir, &job, &selected, &app_plan, &mut parts);
    let Ctx { items, stopped, .. } = ctx;

    let categories = states
        .iter()
        .map(|s| {
            CategoryRecord::new(
                s.category,
                selected.contains(&s.category),
                s.availability.reason(),
            )
        })
        .collect();
    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        created_at: utc_iso(job.now),
        tool_version: crate::VERSION.into(),
        source: info.clone(),
        categories,
        parts: parts.clone(),
        options: BackupOptions {
            compression_level: job.level,
            excludes: job.excludes.clone(),
        },
        apps: records,
    };
    dir.write_json("manifest.json", &manifest)?;
    dir.write_checksums(&parts)?;
    let report = Report {
        job: "backup".into(),
        device: device_label(&info),
        started_at,
        finished_at: utc_iso(now_secs()),
        stopped,
        items,
    };
    dir.write_json("report.json", &report)?;
    sink.emit(&Event::Finished {
        report: report.clone(),
        backup: Some(dir.root().display().to_string()),
    });
    Ok((dir.root().to_path_buf(), report))
}

pub struct RestoreJob<'a> {
    pub device: &'a dyn Device,
    pub backup: PathBuf,
    pub password: Option<Password>,
    pub only: Option<Vec<CategoryId>>,
    pub conflict: Conflict,
    pub reconnect_timeout: Duration,
    pub space_reserve: u64,
    pub journal: Journal,
    /// Packages to restore (None: every app in the backup).
    pub apps: Option<Vec<String>>,
    /// The user agreed to pause Play Protect's USB checks while apps are installed.
    pub pause_play_protect: bool,
    /// The user agreed to replace the data of apps already on the phone.
    pub confirm_app_data: bool,
    /// The user agreed to restart the phone's screen (Android framework) for device IDs.
    pub confirm_device_id: bool,
    /// How long the framework may take to come back after a device ID restore.
    pub framework_timeout: Duration,
    /// How long the phone settles before a device ID restore stops its framework, so the
    /// installs and grants just made are on disk (`framework::SETTLE_BEFORE_STOP`).
    pub framework_settle: Duration,
    /// How long the phone may take to finish an install before the user is told to look at
    /// it (`apps::INSTALL_NOTICE_AFTER`).
    pub install_notice_after: Duration,
}

impl<'a> RestoreJob<'a> {
    pub fn new(device: &'a dyn Device, backup: PathBuf) -> Self {
        RestoreJob {
            device,
            backup,
            password: None,
            only: None,
            conflict: Conflict::KeepPhone,
            reconnect_timeout: RECONNECT_TIMEOUT,
            space_reserve: RESTORE_RESERVE_BYTES,
            journal: Journal::in_state_dir(),
            apps: None,
            pause_play_protect: false,
            confirm_app_data: false,
            confirm_device_id: false,
            framework_timeout: crate::device::framework::FRAMEWORK_TIMEOUT,
            framework_settle: crate::device::framework::SETTLE_BEFORE_STOP,
            install_notice_after: crate::category::apps::INSTALL_NOTICE_AFTER,
        }
    }
}

/// What a restore will do, worked out before anything changes; the CLI shows it and asks.
#[derive(Debug, Clone)]
pub struct RestorePlan {
    pub states: Vec<CategoryState>,
    pub selected: Vec<CategoryId>,
    pub skipped: Vec<ItemReport>,
    /// App records in scope (every app, or those named with --apps).
    pub apps: Vec<AppRecord>,
    pub media: Vec<(String, Vec<PartInfo>)>,
    pub wifi: Vec<PartInfo>,
    pub deviceid: Vec<PartInfo>,
    /// Parts of the selected app series (APK and data), by series name.
    pub app_parts: BTreeMap<String, Vec<PartInfo>>,
    /// Series this phonehop does not know (made by a newer one).
    pub unknown: Vec<(String, CategoryId)>,
    /// Failed items of a damaged or hand-made backup: app records whose package or installer
    /// is not a valid package name, series whose parts name the wrong category. Nothing of
    /// them reaches the phone.
    pub rejected: Vec<ItemReport>,
}

impl RestorePlan {
    pub fn wants(&self, c: CategoryId) -> bool {
        self.selected.contains(&c)
    }

    pub fn installs(&self) -> usize {
        if !self.wants(CategoryId::Apps) {
            return 0;
        }
        self.apps
            .iter()
            .filter(|a| self.app_parts.contains_key(&a.apk_series()))
            .count()
    }

    pub fn permission_apps(&self) -> usize {
        if !self.wants(CategoryId::Permissions) {
            return 0;
        }
        self.apps
            .iter()
            .filter(|a| !a.permissions.is_empty())
            .count()
    }

    pub fn data_apps(&self) -> usize {
        if !self.wants(CategoryId::AppData) {
            return 0;
        }
        self.apps
            .iter()
            .filter(|a| self.app_parts.contains_key(&a.data_series()))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.media.is_empty()
            && self.installs() == 0
            && self.permission_apps() == 0
            && self.data_apps() == 0
            && self.wifi.is_empty()
            && self.deviceid.is_empty()
    }
}

pub fn plan_restore(
    target: &DeviceInfo,
    manifest: &Manifest,
    encrypted: bool,
    only: Option<&[CategoryId]>,
    apps: Option<&[String]>,
) -> Result<RestorePlan> {
    let states = restore_states(&manifest.facts(encrypted), target);
    let (selected, skipped) = select(&states, only);
    // A backup is untrusted input: its package and installer names go into phone commands
    // and root paths, so only valid ones are used.
    let (mut records, mut invalid): (Vec<AppRecord>, Vec<AppRecord>) = manifest
        .apps
        .iter()
        .cloned()
        .partition(|a| invalid_app_reason(a).is_none());
    if let Some(names) = apps {
        invalid.retain(|a| names.contains(&a.package));
        if let Some(n) = names
            .iter()
            .find(|n| !records.iter().any(|a| &a.package == *n))
        {
            return Err(Error::Usage(format!(
                "app {n} is not in this backup (see `phonehop inspect`)"
            )));
        }
        records.retain(|a| names.contains(&a.package));
    }
    let mut plan = RestorePlan {
        states,
        selected,
        skipped,
        apps: records,
        media: Vec::new(),
        wifi: Vec::new(),
        deviceid: Vec::new(),
        app_parts: BTreeMap::new(),
        unknown: Vec::new(),
        rejected: Vec::new(),
    };
    for (series, parts) in manifest.series() {
        let category = parts[0].category;
        let wanted = plan.selected.contains(&category);
        let kind = SeriesKind::parse(&series);
        // The category decides what was picked and what is locked, so it must be the true one.
        if !parts.iter().all(|p| kind.allows(p.category)) {
            plan.rejected.push(ItemReport {
                item: series.escape_debug().to_string(),
                category,
                outcome: Outcome::Failed {
                    error: "its parts name the wrong category, so nothing of it was sent to the phone (the backup is damaged or was edited)".into(),
                },
                warnings: Vec::new(),
            });
            continue;
        }
        match kind {
            SeriesKind::Unknown => plan.unknown.push((series, category)),
            _ if !wanted => {}
            SeriesKind::Media { .. } => plan.media.push((series, parts)),
            SeriesKind::AppApk { .. } | SeriesKind::AppData { .. } => {
                plan.app_parts.insert(series, parts);
            }
            SeriesKind::Wifi => plan.wifi = parts,
            SeriesKind::DeviceId => plan.deviceid = parts,
        }
    }
    for rec in &invalid {
        let error = invalid_app_reason(rec).unwrap_or_default();
        for (c, has) in [
            (
                CategoryId::Apps,
                plan.app_parts.contains_key(&rec.apk_series()),
            ),
            (CategoryId::Permissions, !rec.permissions.is_empty()),
            (
                CategoryId::AppData,
                plan.app_parts.contains_key(&rec.data_series()),
            ),
        ] {
            if has && plan.wants(c) {
                plan.rejected.push(ItemReport {
                    item: format!("{}:{}", c.id(), rec.package.escape_debug()),
                    category: c,
                    outcome: Outcome::Failed {
                        error: error.clone(),
                    },
                    warnings: Vec::new(),
                });
            }
        }
    }
    Ok(plan)
}

/// Why an app record from a backup cannot be used, if it cannot.
fn invalid_app_reason(rec: &AppRecord) -> Option<String> {
    const WHY: &str = "is not a valid Android package name, so nothing of this app was sent to the phone (the backup is damaged or was edited)";
    if !valid_package(&rec.package) {
        return Some(format!("\"{}\" {WHY}", rec.package.escape_debug()));
    }
    match &rec.installer {
        Some(i) if !valid_package(i) => {
            Some(format!("its installer \"{}\" {WHY}", i.escape_debug()))
        }
        _ => None,
    }
}

pub fn run_restore(job: RestoreJob<'_>, sink: &mut dyn EventSink) -> Result<Report> {
    let dev = job.device;
    let info = dev.info().clone();
    let started_at = utc_iso(now_secs());
    let _phone = job.journal.lock_phone_for_job(&info.serial)?;
    for message in journal::recover(dev, &job.journal)? {
        sink.emit(&Event::Notice { message });
    }
    let dir = BackupDir::open(&job.backup, job.password.clone())?;
    let manifest: Manifest = dir.read_json("manifest.json")?;
    let plan = plan_restore(
        &info,
        &manifest,
        dir.header().encrypted,
        job.only.as_deref(),
        job.apps.as_deref(),
    )?;
    if plan.is_empty() {
        let mut why = plan.skipped.clone();
        why.extend(plan.rejected.iter().cloned());
        return Err(nothing_to_do("restore", &why));
    }
    let mut items = plan.skipped.clone();
    items.extend(plan.rejected.iter().cloned());
    for (series, category) in &plan.unknown {
        items.push(ItemReport {
            item: series.clone(),
            category: *category,
            outcome: Outcome::Skipped {
                reason: "made by a newer phonehop; update phonehop to restore it".into(),
            },
            warnings: Vec::new(),
        });
    }
    let series = plan.media.clone();
    let needed: u64 = series
        .iter()
        .flat_map(|(_, p)| p)
        .map(|p| p.uncompressed_bytes)
        .sum();
    let tops: Vec<String> = series
        .iter()
        .map(|(s, _)| s.strip_prefix("media/").unwrap_or(s).to_string())
        .collect();
    // What the phone already has in these folders: identical files are skipped, others kept.
    let existing = if series.is_empty() {
        HashMap::new()
    } else {
        shared_storage::existing_files(dev, &tops)?
    };
    let free = free_space(dev)?;
    // The backup's total is what gets written only when the phone has none of these files;
    // otherwise the guard in the stream decides, file by file.
    let up_front = needed.saturating_add(job.space_reserve);
    if !series.is_empty() && existing.is_empty() && up_front > free {
        return Err(Error::NoSpace {
            needed: up_front,
            available: free,
        });
    }
    let names: Vec<String> = series
        .iter()
        .zip(&tops)
        .map(|((_, p), t)| format!("{}:{t}", p[0].category.id()))
        .collect();
    let app_bytes: u64 = plan.apps.iter().map(|a| a.apk_bytes + a.data_bytes).sum();
    sink.emit(&Event::Started {
        job: "restore".into(),
        device: device_label(&info),
        items: apps::item_names(&plan)
            .into_iter()
            .chain(names.iter().cloned())
            .chain(system::restore_item_names(&plan))
            .collect(),
        total_bytes: needed + app_bytes,
    });
    for it in &items {
        sink.emit(&Event::ItemFinished { report: it.clone() });
    }

    // 1–3: apps, permissions, app data (spec §8.2).
    let mut ctx = Ctx {
        dev,
        sink: &mut *sink,
        items,
        stopped: None,
        reconnect_timeout: job.reconnect_timeout,
    };
    let not_updated = apps::restore_apps(&mut ctx, &dir, &job, &plan);
    let Ctx {
        mut items,
        mut stopped,
        ..
    } = ctx;

    // 4: photos and files. Files an interrupted earlier restore of this backup was writing
    // are ours to replace (spec §8.5).
    let mut replace: HashSet<String> = HashSet::new();
    let mut earlier: Vec<(u64, String)> = Vec::new();
    let mut media_log: Option<(u64, String, RestoreLog)> = None;
    if !series.is_empty() {
        let backup_id = format!("{}|{}", manifest.created_at, manifest.source.serial);
        for e in job.journal.pending(&info.serial)? {
            if let Change::RestoreFiles { backup, log } = &e.change {
                if *backup == backup_id {
                    for p in journal::read_log(&job.journal.log_path(log))? {
                        replace.insert(p.to_lowercase());
                    }
                    earlier.push((e.id, log.clone()));
                }
            }
        }
        if !replace.is_empty() {
            sink.emit(&Event::Notice {
                message: format!(
                    "An earlier restore of this backup was cut short; {} file(s) it was writing are replaced if they differ.",
                    replace.len()
                ),
            });
        }
        // Recorded only once the restore really starts: a refused one leaves nothing to finish.
        let log_name = format!("restore-{}-{}.log", now_secs(), std::process::id());
        let log = RestoreLog::create(&job.journal.log_path(&log_name))?;
        let id = job.journal.record(
            &info.serial,
            Change::RestoreFiles {
                backup: backup_id,
                log: log_name.clone(),
            },
        )?;
        media_log = Some((id, log_name, log));
    }
    // App installs took space since `free` was measured.
    let free_now = if plan.installs() > 0 && !series.is_empty() {
        free_space_if_told(dev)
            .ok()
            .flatten()
            .map_or(free, |now| now.min(free))
    } else {
        free
    };
    let mut budget = free_now.saturating_sub(job.space_reserve);
    let mut restored_all: Vec<String> = Vec::new();
    let mut phone_gone = false;
    // A series failed after files went into its stream: one may be cut short on the phone.
    let mut failed_mid_stream = false;
    for ((_, parts), item) in series.iter().zip(&names) {
        let category = parts[0].category;
        if stopped.is_some() {
            items.push(not_reached(item, category));
            continue;
        }
        let total: u64 = parts.iter().map(|p| p.uncompressed_bytes).sum();
        sink.emit(&Event::ItemStarted {
            item: item.clone(),
            bytes_total: total,
        });
        let mut retried = false;
        // A file of this series went into a stream (and into the restore log).
        let mut sent_any = false;
        // Across attempts: files a broken stream was writing and no later attempt finished,
        // and the most space any attempt took.
        let mut cut: BTreeSet<String> = BTreeSet::new();
        let mut charged = 0u64;
        let report = loop {
            let (mut done, mut shown) = (0u64, 0u64);
            let rules = shared_storage::RestoreRules {
                existing: &existing,
                conflict: job.conflict,
                budget,
                replace: &replace,
            };
            let mut s = shared_storage::RestoreStats::default();
            let result = shared_storage::restore_series(
                dev,
                dir.root(),
                parts,
                dir.password(),
                &rules,
                &mut s,
                &mut |n| {
                    done += n;
                    if done - shown >= PROGRESS_STEP {
                        shown = done;
                        sink.emit(&Event::Progress {
                            item: item.clone(),
                            bytes_done: done,
                            bytes_total: total,
                        });
                    }
                },
                &mut |p| {
                    sent_any = true;
                    match media_log.as_mut() {
                        Some((_, _, log)) => log.append(p),
                        None => Ok(()),
                    }
                },
            );
            if done > shown {
                sink.emit(&Event::Progress {
                    item: item.clone(),
                    bytes_done: done,
                    bytes_total: total,
                });
            }
            charged = charged.max(s.charged);
            let writing = s.in_flight.take();
            for p in &s.restored {
                if Some(p) != writing.as_ref() {
                    cut.remove(p);
                }
            }
            cut.extend(writing);
            s.warnings.extend(cut_short(&cut));
            match result {
                Ok(()) if s.full => {
                    restored_all.extend(s.restored.iter().cloned());
                    stopped = Some("the phone is full".into());
                    break ItemReport {
                        item: item.clone(),
                        category,
                        outcome: Outcome::Failed {
                            error: format!(
                                "the phone is full: {} restored, {} not restored. Free up space and run the restore again; files already there are skipped.",
                                count_files(s.files),
                                count_files(s.not_restored)
                            ),
                        },
                        warnings: s.warnings,
                    };
                }
                Ok(()) => {
                    restored_all.extend(s.restored.iter().cloned());
                    let detail = format!(
                        "{} files restored ({}), {} already there, {} kept the phone's own version",
                        s.files,
                        mb(s.bytes),
                        s.identical,
                        s.conflicts
                    );
                    break ItemReport {
                        item: item.clone(),
                        category,
                        outcome: Outcome::Done { detail },
                        warnings: s.warnings,
                    };
                }
                Err(Error::DeviceGone(serial)) if !retried => {
                    retried = true;
                    sink.emit(&Event::Waiting {
                        reason: format!(
                            "Phone {serial} disconnected. Plug it back in; waiting up to {} seconds.",
                            job.reconnect_timeout.as_secs()
                        ),
                    });
                    // Retry against what the phone had before this job: a file the broken
                    // stream left half-written is ours to replace, not the phone's own version.
                    if let Err(e) = dev.wait_until_back(job.reconnect_timeout) {
                        stopped = Some(e.to_string());
                        phone_gone = true;
                        break failed_with_cut(item, category, &e, &cut);
                    }
                }
                Err(e) => {
                    if is_fatal(&e) {
                        stopped = Some(e.to_string());
                    }
                    phone_gone |= matches!(e, Error::DeviceGone(_));
                    break failed_with_cut(item, category, &e, &cut);
                }
            }
        };
        failed_mid_stream |= sent_any && matches!(report.outcome, Outcome::Failed { .. });
        // Whatever an attempt wrote takes space, even when the series then failed.
        budget = budget.saturating_sub(charged);
        sink.emit(&Event::ItemFinished {
            report: report.clone(),
        });
        items.push(report);
    }

    if !restored_all.is_empty() && !phone_gone {
        let outcome = match shared_storage::rescan(dev, &restored_all) {
            Ok(()) => Outcome::Done {
                detail: "gallery and file apps will show the restored files".into(),
            },
            Err(e) => Outcome::Failed {
                error: format!("{e}; restart the phone to make restored photos appear"),
            },
        };
        let r = ItemReport {
            item: "media-scan".into(),
            category: CategoryId::Photos,
            outcome,
            warnings: vec![],
        };
        sink.emit(&Event::ItemFinished { report: r.clone() });
        items.push(r);
    }
    // Every media series finished, or failed before sending a file: nothing is left cut
    // short, by this run or earlier ones. Otherwise the next restore of this backup replaces
    // those files.
    if let Some((id, log_name, _)) = media_log.take() {
        if stopped.is_none() && !phone_gone && !failed_mid_stream {
            for (eid, log) in earlier.into_iter().chain([(id, log_name)]) {
                let _ = std::fs::remove_file(job.journal.log_path(&log));
                job.journal.clear(eid)?;
            }
        }
    }

    // 6–7: Wi-Fi, then device ID last (it restarts the Android framework).
    let mut ctx = Ctx {
        dev,
        sink: &mut *sink,
        items,
        stopped,
        reconnect_timeout: job.reconnect_timeout,
    };
    system::restore_system(&mut ctx, &dir, &job, &plan, &not_updated);
    let Ctx { items, stopped, .. } = ctx;

    let report = Report {
        job: "restore".into(),
        device: device_label(&info),
        started_at,
        finished_at: utc_iso(now_secs()),
        stopped,
        items,
    };
    sink.emit(&Event::Finished {
        report: report.clone(),
        backup: None,
    });
    Ok(report)
}

#[cfg(test)]
mod tests;
