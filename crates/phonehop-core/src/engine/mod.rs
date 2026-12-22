//! Jobs: plan → run → events → report. Faces only build jobs and render events.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::category::apps::InstallStep;
use crate::category::shared_storage::{self, Conflict, PhoneSkips, TopEntry};
use crate::device::cmd::Cmd;
use crate::device::parse::parse_df_available_kb;
use crate::device::{Device, DeviceInfo, STORAGE_ROOT};
use crate::format::header::FORMAT_VERSION;
use crate::format::manifest::{
    AppRecord, BackupOptions, CategoryRecord, Manifest, SeriesKind, valid_package,
};
use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::{BackupDir, PartInfo, Password};
use crate::journal::{self, Change, Journal, RestoreLog};
use crate::model::capability::{
    Availability, CategoryId, CategoryState, Reason, backup_states, restore_states,
};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

mod apps;
mod system;

pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
pub const PROGRESS_STEP: u64 = 1024 * 1024;

/// Space a restore leaves free on the phone: Android slows down and apps fail when storage
/// is nearly full, and folders and file system overhead are not counted per file.
pub const RESTORE_RESERVE_BYTES: u64 = 100 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Done { detail: String },
    Skipped { reason: String },
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemReport {
    pub item: String,
    pub category: CategoryId,
    #[serde(flatten)]
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub job: String,
    pub device: String,
    pub started_at: String,
    pub finished_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    pub items: Vec<ItemReport>,
}

impl Report {
    /// Chosen items that were not done: failed, or not reached before the job stopped. Items
    /// skipped on purpose (locked, left out by a rule) are not among them.
    pub fn not_done(&self) -> impl Iterator<Item = &ItemReport> {
        self.items.iter().filter(|i| match &i.outcome {
            Outcome::Failed { .. } => true,
            Outcome::Skipped { reason } => reason == NOT_REACHED,
            Outcome::Done { .. } => false,
        })
    }

    pub fn exit_code(&self) -> i32 {
        if self.stopped.is_some() {
            1
        } else if self
            .items
            .iter()
            .any(|i| matches!(i.outcome, Outcome::Failed { .. }))
        {
            2
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Started {
        job: String,
        device: String,
        items: Vec<String>,
        total_bytes: u64,
    },
    ItemStarted {
        item: String,
        bytes_total: u64,
    },
    Progress {
        item: String,
        bytes_done: u64,
        bytes_total: u64,
    },
    Waiting {
        reason: String,
    },
    /// Something the user should know that is not an item, e.g. an undone earlier change.
    Notice {
        message: String,
    },
    ItemFinished {
        report: ItemReport,
    },
    Finished {
        report: Report,
        backup: Option<String>,
    },
}

pub trait EventSink {
    fn emit(&mut self, e: &Event);
}

impl<F: FnMut(&Event)> EventSink for F {
    fn emit(&mut self, e: &Event) {
        self(e)
    }
}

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

pub(crate) fn failed(item: &str, category: CategoryId, e: &Error) -> ItemReport {
    ItemReport {
        item: item.into(),
        category,
        outcome: Outcome::Failed {
            error: e.to_string(),
        },
        warnings: vec![],
    }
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

/// Why an item a stopped job never got to was skipped. `verify` finds those items by this
/// text (0.1.0 and 0.2.0 wrote the same), so it must not change.
pub(crate) const NOT_REACHED: &str = "the job stopped before this item";

pub(crate) fn not_reached(item: &str, category: CategoryId) -> ItemReport {
    ItemReport {
        item: item.into(),
        category,
        outcome: Outcome::Skipped {
            reason: NOT_REACHED.into(),
        },
        warnings: vec![],
    }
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
    /// installs and grants just made are on disk (`device_id::SETTLE_BEFORE_STOP`).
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
            framework_timeout: crate::category::device_id::FRAMEWORK_TIMEOUT,
            framework_settle: crate::category::device_id::SETTLE_BEFORE_STOP,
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
    let df = Cmd::new("df").args(["-k", STORAGE_ROOT]);
    let free = parse_df_available_kb(&dev.run(&df)?.check(&df)?.text())? * 1024;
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
        dev.run(&df)
            .ok()
            .and_then(|o| parse_df_available_kb(&o.text()).ok())
            .map_or(free, |kb| (kb * 1024).min(free))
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
mod tests {
    use super::*;
    use crate::device::STORAGE_ROOT as R;
    use crate::fake_phone::FakeDevice;

    pub(crate) fn source_phone() -> FakeDevice {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        d.put_file(
            &format!("{R}/Download/doc.pdf"),
            &[7u8; 3000],
            1_600_000_001,
        );
        d
    }

    pub(crate) fn job<'a>(dev: &'a FakeDevice, dest: &Path) -> BackupJob<'a> {
        let mut j = BackupJob::new(dev, dest.to_path_buf());
        j.free_space = |_| Ok(u64::MAX);
        j.reconnect_timeout = Duration::from_millis(10);
        j.now = 1_577_934_245;
        j.journal = crate::journal::Journal::new(dest.join(".state"));
        j
    }

    #[test]
    fn backup_writes_everything_and_reports_done() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        let mut events = Vec::new();
        let (dir, report) = run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
            events.push(e.clone())
        })
        .unwrap();
        for f in [
            "header.json",
            "manifest.json",
            "report.json",
            "checksums.sha256",
            "README.txt",
        ] {
            assert!(dir.join(f).is_file(), "{f}");
        }
        let done: Vec<&str> = report
            .items
            .iter()
            .filter(|i| matches!(i.outcome, Outcome::Done { .. }))
            .map(|i| i.item.as_str())
            .collect();
        assert_eq!(done, vec!["photos:DCIM", "files:Download"]);
        let skipped: Vec<&str> = report
            .items
            .iter()
            .filter(|i| matches!(i.outcome, Outcome::Skipped { .. }))
            .map(|i| i.item.as_str())
            .collect();
        assert_eq!(
            skipped,
            vec!["appdata", "wifi"],
            "root-only rows, shown with their reason"
        );
        assert_eq!(report.exit_code(), 0);
        assert!(matches!(events.first(), Some(Event::Started { .. })));
        assert!(matches!(events.last(), Some(Event::Finished { .. })));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Progress {
                bytes_done: 3000,
                ..
            }
        )));
        for cmd in dev.log() {
            assert!(
                cmd.starts_with("ls ")
                    || cmd.starts_with("du ")
                    || cmd.starts_with("tar -c")
                    || cmd.starts_with("pm list packages"),
                "backup must only read: {cmd}"
            );
        }
    }

    #[test]
    fn nothing_selectable_is_a_usage_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Contacts]);
        let err = run_backup(j, &mut |_: &Event| {}).unwrap_err().to_string();
        assert!(err.contains("Coming in a later version"), "{err}");
    }

    #[test]
    fn not_enough_space_stops_before_creating_anything() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        let mut j = job(&dev, tmp.path());
        j.free_space = |_| Ok(10);
        assert!(matches!(
            run_backup(j, &mut |_: &Event| {}),
            Err(Error::NoSpace { .. })
        ));
        let made: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != ".state") // the test's state folder, not the backup's
            .collect();
        assert!(made.is_empty(), "{made:?}");
    }

    #[test]
    fn excluded_folders_need_no_space_and_are_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.put_file("/storage/emulated/0/Movies/big.mp4", &[1; 900_000], 1);
        dev.put_file("/storage/emulated/0/DCIM/Old/big.jpg", &[1; 900_000], 1);
        let mut j = job(&dev, tmp.path());
        j.excludes = vec!["Movies".into(), "DCIM/Old".into()];
        j.free_space = |_| Ok(500_000);
        let mut total = 0;
        let (_, report) = run_backup(j, &mut |e: &Event| {
            if let Event::Started { total_bytes, .. } = e {
                total = *total_bytes;
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0);
        assert!(total < 500_000, "{total}");
        let movies = report
            .items
            .iter()
            .find(|i| i.item == "photos:Movies")
            .unwrap();
        assert!(
            matches!(&movies.outcome, Outcome::Skipped { reason } if reason == "left out by the exclude rules"),
            "{movies:?}"
        );
        let tars: Vec<String> = dev
            .log()
            .into_iter()
            .filter(|c| c.starts_with("tar "))
            .collect();
        assert!(!tars.iter().any(|c| c.contains("Movies")), "{tars:?}");
        assert!(
            tars.iter().any(|c| c.contains("--exclude ./DCIM/Old ")),
            "{tars:?}"
        );
    }

    #[test]
    fn one_disconnect_is_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.disconnect_next_stream(1);
        let mut waited = false;
        let (dir, report) = run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
            if matches!(e, Event::Waiting { .. }) {
                waited = true;
            }
        })
        .unwrap();
        assert!(waited);
        assert_eq!(report.exit_code(), 0);
        let m: Manifest = crate::format::BackupDir::open(&dir, None)
            .unwrap()
            .read_json("manifest.json")
            .unwrap();
        assert_eq!(
            m.parts.len(),
            2,
            "the aborted first attempt left no extra parts"
        );
    }

    #[test]
    fn a_second_disconnect_stops_the_job_with_a_report() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.disconnect_next_stream(2);
        let (_dir, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
        assert!(report.stopped.is_some());
        assert_eq!(report.exit_code(), 1);
        let item = |n: &str| report.items.iter().find(|i| i.item == n).unwrap();
        assert!(matches!(
            item("photos:DCIM").outcome,
            Outcome::Failed { .. }
        ));
        assert!(matches!(
            item("files:Download").outcome,
            Outcome::Skipped { .. }
        ));
    }

    #[test]
    fn exit_codes() {
        let item = |o: Outcome| ItemReport {
            item: "x".into(),
            category: CategoryId::Photos,
            outcome: o,
            warnings: vec![],
        };
        let mut r = Report {
            job: "backup".into(),
            device: "d".into(),
            started_at: "a".into(),
            finished_at: "b".into(),
            stopped: None,
            items: vec![item(Outcome::Done { detail: "".into() })],
        };
        assert_eq!(r.exit_code(), 0);
        r.items.push(item(Outcome::Failed { error: "e".into() }));
        assert_eq!(r.exit_code(), 2);
        r.stopped = Some("gone".into());
        assert_eq!(r.exit_code(), 1);
        let json = serde_json::to_string(&r.items[1]).unwrap();
        assert_eq!(
            json,
            r#"{"item":"x","category":"photos","outcome":"failed","error":"e"}"#
        );
    }

    use crate::category::shared_storage::Conflict;
    use crate::format::Password;

    fn backup_of(dev: &FakeDevice, dest: &Path, pw: Option<&str>) -> PathBuf {
        let mut j = job(dev, dest);
        j.password = pw.map(Password::new);
        j.work_factor = Some(10);
        run_backup(j, &mut |_: &Event| {}).unwrap().0
    }

    fn restore_job<'a>(dev: &'a FakeDevice, backup: &Path, pw: Option<&str>) -> RestoreJob<'a> {
        let mut j = RestoreJob::new(dev, backup.to_path_buf());
        j.password = pw.map(Password::new);
        j.reconnect_timeout = Duration::from_millis(10);
        j.journal = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
        j
    }

    #[test]
    fn restore_round_trip_to_a_new_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let target = FakeDevice::android(35).with_serial("NEW01");
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0);
        let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
        assert_eq!(names, vec!["photos:DCIM", "files:Download", "media-scan"]);
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/a.jpg")),
            Some((b"jpeg-a".to_vec(), 1_600_000_000))
        );
        assert_eq!(
            target.file(&format!("{R}/Download/doc.pdf")).unwrap().1,
            1_600_000_001
        );
        assert!(target.log().iter().any(|c| c.starts_with("content call")));
    }

    #[test]
    fn encrypted_restore_needs_the_right_password() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), Some("pw"));
        let target = FakeDevice::android(34);
        assert!(matches!(
            run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}),
            Err(Error::Usage(_))
        ));
        assert!(matches!(
            run_restore(
                restore_job(&target, &backup, Some("bad")),
                &mut |_: &Event| {}
            ),
            Err(Error::WrongPassword)
        ));
        let report = run_restore(
            restore_job(&target, &backup, Some("pw")),
            &mut |_: &Event| {},
        )
        .unwrap();
        assert_eq!(report.exit_code(), 0);
        assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    }

    #[test]
    fn only_files_and_full_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let target = FakeDevice::android(34);
        let mut j = restore_job(&target, &backup, None);
        j.only = Some(vec![CategoryId::Files]);
        run_restore(j, &mut |_: &Event| {}).unwrap();
        assert!(target.exists(&format!("{R}/Download/doc.pdf")));
        assert!(!target.exists(&format!("{R}/DCIM/Camera/a.jpg")));

        let full = FakeDevice::android(34);
        full.set_free_kb(1);
        assert!(matches!(
            run_restore(restore_job(&full, &backup, None), &mut |_: &Event| {}),
            Err(Error::NoSpace { .. })
        ));
    }

    #[test]
    fn restore_retries_once_after_disconnect() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let target = FakeDevice::android(34);
        target.disconnect_next_stream(1);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0);
        assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    }

    #[test]
    fn a_file_cut_off_by_a_disconnect_is_restored_whole_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(34);
        let video = vec![5u8; 20_000];
        src.put_file(&format!("{R}/DCIM/Camera/v.mp4"), &video, 1_600_000_000);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        // Headers of DCIM, DCIM/Camera and v.mp4, then 8000 of its 20000 bytes.
        target.cut_next_restore_after(3 * 512 + 8_000);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let (data, mtime) = target.file(&format!("{R}/DCIM/Camera/v.mp4")).unwrap();
        assert_eq!((data.len(), mtime), (video.len(), 1_600_000_000));
        assert!(data == video);
    }

    #[test]
    fn a_skipped_link_shows_in_the_restore_report() {
        let tmp = tempfile::tempdir().unwrap();
        let src = source_phone();
        src.put_link(&format!("{R}/DCIM/Camera/latest.jpg"), "a.jpg");
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.items[0].item, "photos:DCIM");
        assert_eq!(report.items[0].warnings.len(), 1, "{report:?}");
        assert!(!target.exists(&format!("{R}/DCIM/Camera/latest.jpg")));
    }

    fn camera_phone(files: &[(&str, usize)]) -> FakeDevice {
        let d = FakeDevice::android(34);
        for (i, (name, len)) in files.iter().enumerate() {
            d.put_file(
                &format!("{R}/DCIM/Camera/{name}"),
                &vec![i as u8; *len],
                1_600_000_000 + i as u64,
            );
        }
        d
    }

    #[test]
    fn progress_comes_in_steps_not_per_read() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("v.mp4", 8 * 1024 * 1024)]);
        let mut n = 0;
        let mut count = |e: &Event| {
            if matches!(e, Event::Progress { .. }) {
                n += 1;
            }
        };
        let (backup, _) = run_backup(job(&src, tmp.path()), &mut count).unwrap();
        assert!((1..=10).contains(&n), "backup sent {n} progress events");
        n = 0;
        let target = FakeDevice::android(34);
        let mut count = |e: &Event| {
            if matches!(e, Event::Progress { .. }) {
                n += 1;
            }
        };
        run_restore(restore_job(&target, &backup, None), &mut count).unwrap();
        assert!((1..=10).contains(&n), "restore sent {n} progress events");
    }

    #[test]
    fn a_nearly_full_phone_still_gets_the_files_it_misses() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("big.mp4", 40_000), ("new.jpg", 3_000)]);
        let backup = backup_of(&src, tmp.path(), None);
        let target = camera_phone(&[("big.mp4", 40_000)]);
        target.set_free_kb(8);
        let mut j = restore_job(&target, &backup, None);
        j.space_reserve = 0;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let (data, _) = target.file(&format!("{R}/DCIM/Camera/new.jpg")).unwrap();
        assert_eq!(data.len(), 3_000);
    }

    #[test]
    fn running_out_of_space_stops_at_a_file_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("f1.jpg", 6_000), ("f2.jpg", 6_000), ("f3.jpg", 6_000)]);
        src.put_file(&format!("{R}/Download/d.pdf"), b"d", 1);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
        // Each file takes 8 KiB (rounded up to 4 KiB blocks): two fit, the third doesn't.
        target.set_free_kb(20);
        let mut j = restore_job(&target, &backup, None);
        j.space_reserve = 0;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 1, "{report:?}");
        assert!(report.stopped.is_some());
        for f in ["f1.jpg", "f2.jpg"] {
            let (data, _) = target.file(&format!("{R}/DCIM/Camera/{f}")).unwrap();
            assert_eq!(data.len(), 6_000, "{f}");
        }
        assert!(!target.exists(&format!("{R}/DCIM/Camera/f3.jpg")));
        let photos = &report.items[0];
        assert_eq!(photos.item, "photos:DCIM");
        match &photos.outcome {
            Outcome::Failed { error } => assert!(
                error.contains("2 files restored") && error.contains("1 file not restored"),
                "{error}"
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(report.items[1].item, "files:Download");
        assert!(matches!(report.items[1].outcome, Outcome::Skipped { .. }));
        assert!(report.items.iter().any(|i| i.item == "media-scan"));
    }

    #[test]
    fn space_used_by_a_failed_series_still_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("f.jpg", 6_000)]);
        src.put_file(&format!("{R}/Download/d.pdf"), &[1u8; 6_000], 1);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
        target.set_free_kb(12);
        // DCIM's tar writes f.jpg (8 KiB), then reports an error: that space is used all the same.
        target.fail_next_restore_exit(1);
        let mut j = restore_job(&target, &backup, None);
        j.space_reserve = 0;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert!(target.exists(&format!("{R}/DCIM/Camera/f.jpg")));
        assert!(!target.exists(&format!("{R}/Download/d.pdf")), "{report:?}");
        assert_eq!(report.exit_code(), 1);
    }

    #[test]
    fn every_file_a_broken_stream_may_have_cut_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        // First try breaks inside b.mp4; the retry breaks earlier, inside a.mp4.
        target.cut_next_restore_after(3 * 512 + 20_480 + 512 + 8_000);
        target.cut_next_restore_after(3 * 512 + 8_000);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 1);
        let w = &report.items[0].warnings;
        for f in ["DCIM/Camera/a.mp4", "DCIM/Camera/b.mp4"] {
            assert!(w.iter().any(|x| x.contains(f)), "{f}: {w:?}");
        }
    }

    #[test]
    fn a_kept_phone_file_is_named_with_both_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        let files = report
            .items
            .iter()
            .find(|i| i.item == "files:Download")
            .unwrap();
        assert!(
            files.warnings.iter().any(|w| w.contains("Download/doc.pdf")
                && w.contains("4 bytes")
                && w.contains("3000 bytes")),
            "{files:?}"
        );
    }

    #[test]
    fn a_file_in_flight_when_the_phone_is_lost_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("v.mp4", 20_000)]);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        target.cut_next_restore_after(3 * 512 + 8_000);
        target.stay_gone();
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 1);
        let photos = &report.items[0];
        assert!(
            photos
                .warnings
                .iter()
                .any(|w| w.contains("DCIM/Camera/v.mp4") && w.contains("delete it")),
            "{photos:?}"
        );
    }

    #[test]
    fn damaged_part_fails_its_item_only() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let m: Manifest = crate::format::BackupDir::open(&backup, None)
            .unwrap()
            .read_json("manifest.json")
            .unwrap();
        let p = backup.join(&m.parts[0].path);
        let mut b = std::fs::read(&p).unwrap();
        b[10] ^= 1;
        std::fs::write(&p, b).unwrap();
        let target = FakeDevice::android(34);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 2);
        assert!(matches!(report.items[0].outcome, Outcome::Failed { .. }));
        assert!(matches!(report.items[1].outcome, Outcome::Done { .. }));
    }

    #[test]
    fn conflict_policy_is_passed_through() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
        run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(
            target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
            b"mine"
        );
        let mut j = restore_job(&target, &backup, None);
        j.conflict = Conflict::Overwrite;
        run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(
            target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
            vec![7u8; 3000]
        );
    }

    #[test]
    fn device_id_is_left_out_unless_asked_for() {
        let states: Vec<CategoryState> = CategoryId::ALL
            .into_iter()
            .map(|category| CategoryState {
                category,
                availability: Availability::Available,
            })
            .collect();
        let (sel, _) = select(&states, None);
        assert!(!sel.contains(&CategoryId::DeviceId) && sel.contains(&CategoryId::Apps));
        let (sel, _) = select(&states, Some(&[CategoryId::DeviceId]));
        assert_eq!(sel, vec![CategoryId::DeviceId]);
    }

    #[test]
    fn a_restore_cut_short_is_finished_by_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("v.mp4", 20_000)]);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        target.cut_next_restore_after(3 * 512 + 8_000);
        target.stay_gone();
        let first = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(first.exit_code(), 1);
        assert!(
            target
                .file(&format!("{R}/DCIM/Camera/v.mp4"))
                .unwrap()
                .0
                .len()
                < 20_000
        );

        target.come_back();
        let mut notes = Vec::new();
        let second = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
            if let Event::Notice { message } = e {
                notes.push(message.clone());
            }
        })
        .unwrap();
        assert_eq!(second.exit_code(), 0, "{second:?}");
        assert_eq!(
            target
                .file(&format!("{R}/DCIM/Camera/v.mp4"))
                .unwrap()
                .0
                .len(),
            20_000
        );
        assert!(notes.iter().any(|n| n.contains("cut short")), "{notes:?}");
        let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
        assert!(j.pending(&target.info().serial).unwrap().is_empty());
        let logs = std::fs::read_dir(j.dir()).unwrap().filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".log")
        });
        assert_eq!(logs.count(), 0, "finished logs are deleted");
    }

    #[test]
    fn a_series_that_failed_mid_stream_is_finished_by_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("v.mp4", 20_000)]);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        // tar on the phone gives up inside v.mp4 and exits with an error; the phone stays.
        target.cut_next_restore_after(3 * 512 + 8_000);
        target.fail_next_restore_exit(2);
        let first = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(first.exit_code(), 2, "{first:?}");
        assert!(
            target
                .file(&format!("{R}/DCIM/Camera/v.mp4"))
                .unwrap()
                .0
                .len()
                < 20_000
        );
        let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
        assert_eq!(
            j.pending(&target.info().serial).unwrap().len(),
            1,
            "kept for the next run"
        );

        let second = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(second.exit_code(), 0, "{second:?}");
        assert_eq!(
            target
                .file(&format!("{R}/DCIM/Camera/v.mp4"))
                .unwrap()
                .0
                .len(),
            20_000
        );
        assert!(j.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_series_that_failed_before_sending_leaves_nothing_to_finish() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let part = backup.join("media/Download.0001.tar.zst");
        let mut b = std::fs::read(&part).unwrap();
        b[0] ^= 1;
        std::fs::write(&part, b).unwrap();
        let target = FakeDevice::android(34);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 2, "{report:?}");
        assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
        let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
        assert!(j.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_restore_that_cannot_start_leaves_nothing_to_finish() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), None);
        let full = FakeDevice::android(34);
        full.set_free_kb(1);
        assert!(matches!(
            run_restore(restore_job(&full, &backup, None), &mut |_: &Event| {}),
            Err(Error::NoSpace { .. })
        ));
        let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
        assert!(j.pending(&full.info().serial).unwrap().is_empty());
    }

    #[test]
    fn jobs_undo_what_an_earlier_run_left_first() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.set_setting("global", "verifier_verify_adb_installs", "0");
        let j = crate::journal::Journal::new(tmp.path().join(".state"));
        j.record(
            &dev.info().serial,
            crate::journal::Change::Setting {
                namespace: "global".into(),
                key: "verifier_verify_adb_installs".into(),
                old: Some("1".into()),
            },
        )
        .unwrap();
        let mut notes = 0;
        run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
            if matches!(e, Event::Notice { .. }) {
                notes += 1;
            }
        })
        .unwrap();
        assert_eq!(notes, 1);
        assert_eq!(
            dev.setting("global", "verifier_verify_adb_installs")
                .as_deref(),
            Some("1")
        );
    }

    use crate::category::{device_id::SSAID_PATH, wifi::STORE_NEW};
    use crate::device::cmd::RootMode;
    use crate::fake_phone::FakeApp;
    use crate::format::BackupDir;

    const CHAT: &str = "com.example.chat";
    const CAMERA: &str = "android.permission.CAMERA";
    const WIFI_XML: &str = "<WifiConfigStoreData><NetworkList><Network><WifiConfiguration><string name=\"ConfigKey\">&quot;Home&quot;WPA_PSK</string><string name=\"SSID\">&quot;Home&quot;</string><string name=\"PreSharedKey\">&quot;homepass1&quot;</string></WifiConfiguration></Network></NetworkList></WifiConfigStoreData>";
    const SSAID_XML: &str = "<settings version=\"-1\">\n<setting id=\"1\" name=\"10102\" value=\"abcdef0123456789\" package=\"com.example.chat\" defaultValue=\"abcdef0123456789\" defaultSysSet=\"false\" tag=\"null\" />\n</settings>\n";

    fn store() -> FakeApp {
        let mut s = FakeApp::new("com.android.vending", 1);
        s.system = true;
        s
    }

    /// A rooted phone with photos, one store app, its data, a Wi-Fi network and its ID.
    pub(crate) fn app_phone() -> FakeDevice {
        let d = source_phone().with_root(RootMode::Adbd);
        d.install_app(store());
        d.install_app(
            FakeApp::new(CHAT, 7)
                .with_split("config.de")
                .granted_now(&[CAMERA])
                .from_store("com.android.vending"),
        );
        d.put_file(
            &format!("/data/data/{CHAT}/files/hello.txt"),
            b"hello",
            1_600_000_000,
        );
        d.put_file(STORE_NEW, WIFI_XML.as_bytes(), 1);
        d.put_file(SSAID_PATH, SSAID_XML.as_bytes(), 1);
        d
    }

    const EVERYTHING: [CategoryId; 7] = [
        CategoryId::Photos,
        CategoryId::Files,
        CategoryId::Apps,
        CategoryId::Permissions,
        CategoryId::AppData,
        CategoryId::Wifi,
        CategoryId::DeviceId,
    ];

    #[test]
    fn an_encrypted_root_backup_holds_apps_data_wifi_and_device_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        let mut j = job(&dev, tmp.path());
        j.password = Some(Password::new("pw"));
        j.work_factor = Some(10);
        j.only = Some(EVERYTHING.to_vec());
        let (dir, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "photos:DCIM",
                "files:Download",
                "apps:com.example.chat",
                "permissions:com.example.chat",
                "appdata:com.example.chat",
                "wifi",
                "deviceid"
            ]
        );
        let d = BackupDir::open(&dir, Some(Password::new("pw"))).unwrap();
        let m: Manifest = d.read_json("manifest.json").unwrap();
        assert_eq!(m.apps.len(), 1, "the store is a system app");
        let a = &m.apps[0];
        assert_eq!(
            (a.key.as_str(), a.version_code, a.installer.as_deref()),
            ("0001", 7, Some("com.android.vending"))
        );
        assert_eq!(a.apks, vec!["base.apk", "split_config.de.apk"]);
        assert_eq!(a.permissions, vec![CAMERA]);
        assert_eq!(a.data_bytes, 5);
        let paths: Vec<&str> = m.parts.iter().map(|p| p.path.as_str()).collect();
        for want in [
            "apps/0001/apk.0001.tar.zst.age",
            "apps/0001/data.0001.tar.zst.age",
            "wifi.0001.tar.zst.age",
            "deviceid.0001.tar.zst.age",
        ] {
            assert!(paths.contains(&want), "{want} in {paths:?}");
        }
        assert!(
            paths.iter().all(|p| !p.contains("example")),
            "no package names leak: {paths:?}"
        );
        assert!(crate::format::verify::verify(&d).unwrap().ok());
        let text = serde_json::to_string(&m).unwrap();
        assert!(
            !text.contains("homepass1") && !text.contains("abcdef0123456789"),
            "no secrets in the manifest"
        );
    }

    #[test]
    fn a_backup_without_password_leaves_secrets_out_and_names_app_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        let (dir, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let skipped: Vec<&str> = report
            .items
            .iter()
            .filter(|i| matches!(i.outcome, Outcome::Skipped { .. }))
            .map(|i| i.item.as_str())
            .collect();
        assert_eq!(
            skipped,
            vec!["appdata", "wifi"],
            "device IDs are only backed up when asked for"
        );
        let m: Manifest = BackupDir::open(&dir, None)
            .unwrap()
            .read_json("manifest.json")
            .unwrap();
        assert_eq!(m.apps[0].key, CHAT);
        assert_eq!(m.apps[0].data_bytes, 0);
        let wifi = m
            .categories
            .iter()
            .find(|c| c.category == CategoryId::Wifi)
            .unwrap();
        assert_eq!(
            (wifi.reason, wifi.newer_reason),
            (None, Some(Reason::NeedsPassword))
        );
        assert!(
            m.parts
                .iter()
                .any(|p| p.path == "apps/com.example.chat/apk.0001.tar.zst")
        );
        assert!(m.parts.iter().all(|p| !p.path.starts_with("wifi")));
    }

    #[test]
    fn only_the_apps_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        dev.install_app(FakeApp::new("org.example.notes", 2));
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Apps]);
        j.apps = Some(vec!["org.example.notes".into()]);
        let (_, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
        let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
        assert_eq!(names, vec!["apps:org.example.notes"]);
        let mut j = job(&dev, tmp.path());
        j.apps = Some(vec!["com.not.there".into()]);
        assert!(matches!(
            run_backup(j, &mut |_: &Event| {}),
            Err(Error::Usage(_))
        ));
    }

    #[test]
    fn a_disconnect_during_an_apk_is_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        dev.disconnect_next_stream(1);
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Apps]);
        let mut waited = 0;
        let (_, report) = run_backup(j, &mut |e: &Event| {
            if matches!(e, Event::Waiting { .. }) {
                waited += 1;
            }
        })
        .unwrap();
        assert_eq!((report.exit_code(), waited), (0, 1), "{report:?}");
    }

    use crate::category::apps::PLAY_PROTECT_KEY;

    fn full_backup(dir: &Path) -> PathBuf {
        let dev = app_phone();
        let mut j = job(&dev, dir);
        j.password = Some(Password::new("pw"));
        j.work_factor = Some(10);
        j.only = Some(EVERYTHING.to_vec());
        run_backup(j, &mut |_: &Event| {}).unwrap().0
    }

    fn rooted_target() -> FakeDevice {
        let t = FakeDevice::android(35)
            .with_serial("NEW01")
            .with_root(RootMode::Adbd);
        t.install_app(store());
        t.install_app(FakeApp::new("org.other.app", 1));
        t.put_file(SSAID_PATH, b"<settings version=\"-1\">\n</settings>\n", 1);
        t
    }

    fn confirmed<'a>(target: &'a FakeDevice, backup: &Path) -> RestoreJob<'a> {
        let mut j = restore_job(target, backup, Some("pw"));
        j.only = Some(EVERYTHING.to_vec());
        j.confirm_app_data = true;
        j.confirm_device_id = true;
        j.framework_timeout = Duration::from_secs(1);
        j.framework_settle = Duration::ZERO;
        j
    }

    /// A backup of chat's APKs in `dir`, and the restore of it to `target`.
    fn apps_restore<'a>(dir: &Path, target: &'a FakeDevice) -> RestoreJob<'a> {
        let dev = app_phone();
        let mut j = job(&dev, dir);
        j.only = Some(vec![CategoryId::Apps]);
        let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
        let mut j = restore_job(target, &backup, None);
        j.only = Some(vec![CategoryId::Apps]);
        j
    }

    #[test]
    fn a_retried_install_leaves_no_session_behind() {
        for cut_at_commit in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let target = FakeDevice::android(35).with_serial("NEW01");
            if cut_at_commit {
                target.disconnect_on("pm install-commit 101", 1);
            } else {
                target.disconnect_next_stream(1);
            }
            let j = apps_restore(tmp.path(), &target);
            let journal = j.journal.clone();
            let mut waited = 0;
            let report = run_restore(j, &mut |e: &Event| {
                waited += usize::from(matches!(e, Event::Waiting { .. }));
            })
            .unwrap();
            assert_eq!((report.exit_code(), waited), (0, 1), "{report:?}");
            assert!(target.app(CHAT).is_some());
            assert_eq!(target.open_sessions(), 0);
            assert_eq!(journal.pending("NEW01").unwrap(), vec![]);
            let notes = crate::journal::recover(&target, &journal).unwrap();
            assert_eq!(notes, Vec::<String>::new());
        }
    }

    /// The reasons of a restore's Waiting events.
    fn waits(job: RestoreJob<'_>) -> Vec<String> {
        let mut reasons = Vec::new();
        let report = run_restore(job, &mut |e: &Event| {
            if let Event::Waiting { reason } = e {
                reasons.push(reason.clone());
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        reasons
    }

    #[test]
    fn an_install_the_phone_does_not_finish_names_the_app_once() {
        let message = format!(
            "Waiting for the phone: {CHAT} is not installed yet; if the phone asks about it (Play Protect), answer there"
        );
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(35).with_serial("NEW01");
        target.install_commits_take(Duration::from_millis(500));
        let mut j = apps_restore(tmp.path(), &target);
        j.install_notice_after = Duration::from_millis(5);
        assert_eq!(waits(j), vec![message.clone()]);

        // The phone is lost while it asks: the retry does not say it again.
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(35).with_serial("NEW01");
        target.install_commits_take(Duration::from_millis(500));
        target.lose_next_install_commit();
        let mut j = apps_restore(tmp.path(), &target);
        j.install_notice_after = Duration::from_millis(5);
        let got = waits(j);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0], message);
        assert!(got[1].contains("disconnected"), "{got:?}");
    }

    #[test]
    fn a_fast_install_does_not_mention_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(35).with_serial("NEW01");
        let j = apps_restore(tmp.path(), &target);
        assert_eq!(waits(j), Vec::<String>::new());
    }

    #[test]
    fn a_session_of_a_phone_that_stays_away_is_kept_for_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(35).with_serial("NEW01");
        target.disconnect_next_stream(1);
        target.stay_gone();
        let j = apps_restore(tmp.path(), &target);
        let journal = j.journal.clone();
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_ne!(report.exit_code(), 0);
        assert_eq!(journal.pending("NEW01").unwrap().len(), 1);
        target.come_back();
        assert_eq!(
            crate::journal::recover(&target, &journal).unwrap(),
            vec!["An earlier run was interrupted: cancelled an unfinished app install."]
        );
        assert_eq!(target.open_sessions(), 0);
    }

    #[test]
    fn a_root_restore_runs_in_the_spec_order() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "apps:com.example.chat",
                "permissions:com.example.chat",
                "appdata:com.example.chat",
                "photos:DCIM",
                "files:Download",
                "media-scan",
                "wifi",
                "deviceid"
            ]
        );
        let app = target.app(CHAT).unwrap();
        assert_eq!(
            (app.version_code, app.installer.as_deref()),
            (7, Some("com.android.vending"))
        );
        assert_eq!(app.splits, vec!["config.de".to_string()]);
        assert_eq!(app.granted, vec![CAMERA.to_string()]);
        let hello = format!("/data/data/{CHAT}/files/hello.txt");
        assert_eq!(target.file(&hello).unwrap().0, b"hello");
        assert_eq!(target.owner(&hello), Some((app.uid, app.uid)));
        assert_eq!(target.wifi_networks()[0].0, "Home");
        let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
        assert!(
            ssaid.contains(&format!("name=\"{}\" value=\"abcdef0123456789\"", app.uid)),
            "{ssaid}"
        );
        assert!(target.framework_running());
        assert!(
            crate::journal::Journal::new(backup.parent().unwrap().join(".state"))
                .pending("NEW01")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn restoring_again_skips_the_installed_app_and_refreshes_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
        let again = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
        assert_eq!(again.exit_code(), 0, "{again:?}");
        match &again.items[0].outcome {
            Outcome::Skipped { reason } => {
                assert!(reason.contains("already has version 1.7"), "{reason}")
            }
            o => panic!("{o:?}"),
        }
        assert!(
            matches!(again.items[1].outcome, Outcome::Done { .. }),
            "permissions"
        );
        assert!(
            matches!(again.items[2].outcome, Outcome::Done { .. }),
            "app data"
        );
    }

    #[test]
    fn an_unrooted_phone_gets_apps_permissions_and_wifi() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = FakeDevice::android(35).with_serial("PLAIN");
        target.install_app(store());
        let mut j = restore_job(&target, &backup, Some("pw"));
        j.confirm_app_data = true;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let item = |n: &str| {
            report
                .items
                .iter()
                .find(|i| i.item == n)
                .unwrap_or_else(|| panic!("{n}: {report:?}"))
        };
        match &item("appdata").outcome {
            Outcome::Skipped { reason } => assert!(reason.contains("isn't rooted"), "{reason}"),
            o => panic!("{o:?}"),
        }
        assert!(matches!(
            item("apps:com.example.chat").outcome,
            Outcome::Done { .. }
        ));
        assert!(matches!(item("wifi").outcome, Outcome::Done { .. }));
        assert!(
            report.items.iter().all(|i| i.item != "deviceid"),
            "not asked for"
        );
        assert!(!target.exists(&format!("/data/data/{CHAT}/files/hello.txt")));
    }

    #[test]
    fn an_app_for_a_newer_android_is_skipped_with_the_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let src = source_phone();
        let mut app = FakeApp::new(CHAT, 7);
        app.min_sdk = 35;
        src.install_app(app);
        let mut j = job(&src, tmp.path());
        j.only = Some(vec![CategoryId::Apps]);
        let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
        let target = FakeDevice::android(34);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        match &report.items[0].outcome {
            Outcome::Skipped { reason } => {
                assert!(
                    reason.contains("needs Android 15+, this phone has 14"),
                    "{reason}"
                )
            }
            o => panic!("{o:?}"),
        }
        assert!(target.app(CHAT).is_none());
    }

    #[test]
    fn a_second_job_on_the_same_phone_is_refused_before_any_command() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        let job_of_restore = confirmed(&target, &backup);
        let journal = job_of_restore.journal.clone();
        let _held = journal.lock_phone("NEW01").unwrap().unwrap();
        journal.record("NEW01", Change::FrameworkStopped).unwrap();
        let before = target.log().len();
        let err = run_restore(job_of_restore, &mut |_: &Event| {}).unwrap_err();
        assert!(
            err.to_string()
                .contains("another phonehop is working on this phone"),
            "{err}"
        );
        let mut b = job(&target, tmp.path());
        b.journal = journal.clone();
        let err = run_backup(b, &mut |_: &Event| {}).unwrap_err();
        assert!(
            err.to_string()
                .contains("another phonehop is working on this phone"),
            "{err}"
        );
        assert_eq!(target.log().len(), before, "{:?}", target.log());
        assert_eq!(journal.pending("NEW01").unwrap().len(), 1);
    }

    #[test]
    fn a_damaged_journal_stops_a_job_before_any_command() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        let restore = confirmed(&target, &backup);
        let path = restore.journal.dir().join("journal.json");
        std::fs::create_dir_all(restore.journal.dir()).unwrap();
        std::fs::write(&path, "[{").unwrap();
        let mut b = job(&target, tmp.path());
        b.journal = restore.journal.clone();
        let before = target.log().len();
        for err in [
            run_restore(restore, &mut |_: &Event| {}).unwrap_err(),
            run_backup(b, &mut |_: &Event| {}).unwrap_err(),
        ] {
            let err = err.to_string();
            assert!(
                err.contains(&path.display().to_string()) && err.contains("is damaged"),
                "{err}"
            );
        }
        assert_eq!(target.log().len(), before, "{:?}", target.log());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[{");
    }

    /// The install fails (another signer), so the phone keeps its older app, and the data
    /// that app can still read.
    #[test]
    fn data_of_a_newer_version_never_goes_into_an_older_app() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        target.install_app(FakeApp::new(CHAT, 5).signed_by("someone-else"));
        let old = format!("/data/data/{CHAT}/files/old.txt");
        target.put_file(&old, b"old", 1);
        let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
        let item = |n: &str| report.items.iter().find(|i| i.item == n).unwrap();
        assert!(matches!(
            item("apps:com.example.chat").outcome,
            Outcome::Failed { .. }
        ));
        match &item("appdata:com.example.chat").outcome {
            Outcome::Skipped { reason } => assert_eq!(
                reason,
                "the phone has an older version of this app (5) than the backup (7); its data was left as it is"
            ),
            o => panic!("{o:?}"),
        }
        assert_eq!(target.file(&old).unwrap().0, b"old");
        assert!(
            target.log().iter().all(|c| !c.contains("force-stop")),
            "{:?}",
            target.log()
        );
    }

    /// A wiped app is named right away, not only by the next run.
    #[test]
    fn a_half_replaced_app_says_what_to_do() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        target.fail_next_restore_exit(1);
        let mut j = confirmed(&target, &backup);
        j.only = Some(vec![CategoryId::Apps, CategoryId::AppData]);
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        let i = report
            .items
            .iter()
            .find(|i| i.item == "appdata:com.example.chat")
            .unwrap();
        assert!(matches!(i.outcome, Outcome::Failed { .. }), "{i:?}");
        assert!(
            i.warnings
                .iter()
                .any(|w| w.contains("clear the app's data")),
            "{i:?}"
        );
    }

    /// A series is what its name says: a wrong category must not get Wi-Fi or device IDs
    /// past `--only photos`.
    #[test]
    fn parts_with_the_wrong_category_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
        let mut m: Manifest = dir.read_json("manifest.json").unwrap();
        for p in m.parts.iter_mut() {
            if p.series == "wifi" || p.series == "deviceid" {
                p.category = CategoryId::Photos;
            }
        }
        let target = rooted_target();
        let p = plan_restore(target.info(), &m, true, Some(&[CategoryId::Photos]), None).unwrap();
        assert!(p.wifi.is_empty() && p.deviceid.is_empty(), "{p:?}");
        assert_eq!(p.media.len(), 1);
        let names: Vec<&str> = p.rejected.iter().map(|i| i.item.as_str()).collect();
        assert_eq!(names, ["wifi", "deviceid"]);
    }

    #[test]
    fn picked_apps_limit_the_device_ids_too() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        dev.install_app(FakeApp::new("org.example.notes", 1));
        let mut j = job(&dev, tmp.path());
        j.password = Some(Password::new("pw"));
        j.work_factor = Some(10);
        j.only = Some(EVERYTHING.to_vec());
        let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
        let target = rooted_target();
        target.install_app(FakeApp::new(CHAT, 7));
        let mut j = confirmed(&target, &backup);
        j.only = Some(vec![CategoryId::Apps, CategoryId::DeviceId]);
        j.apps = Some(vec!["org.example.notes".into()]);
        run_restore(j, &mut |_: &Event| {}).unwrap();
        let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
        assert!(!ssaid.contains(CHAT), "{ssaid}");
    }

    /// The update failed, so the app on the phone may be someone else's.
    #[test]
    fn an_app_whose_install_failed_gets_no_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        target.install_app(
            FakeApp::new(CHAT, 5)
                .signed_by("someone-else")
                .requesting(&[CAMERA]),
        );
        let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
        let i = report
            .items
            .iter()
            .find(|i| i.item == "permissions:com.example.chat")
            .unwrap();
        assert!(
            matches!(&i.outcome, Outcome::Skipped { reason } if reason.contains("could not be installed")),
            "{i:?}"
        );
        assert!(target.app(CHAT).unwrap().granted.is_empty());
    }

    #[test]
    fn photos_and_files_cannot_be_swapped() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
        let mut m: Manifest = dir.read_json("manifest.json").unwrap();
        for p in m.parts.iter_mut().filter(|p| p.series == "media/Download") {
            p.category = CategoryId::Photos;
        }
        let target = rooted_target();
        let p = plan_restore(target.info(), &m, true, Some(&[CategoryId::Photos]), None).unwrap();
        assert_eq!(p.media.len(), 1, "{:?}", p.media);
        assert_eq!(p.rejected.len(), 1);
    }

    #[test]
    fn an_app_whose_install_failed_gets_no_device_id() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        target.install_app(FakeApp::new(CHAT, 5).signed_by("someone-else"));
        let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
        let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
        assert!(!ssaid.contains(CHAT), "{ssaid}");
        let i = report.items.iter().find(|i| i.item == "deviceid").unwrap();
        assert!(
            i.warnings
                .iter()
                .any(|w| w.contains("could not be installed")),
            "{i:?}"
        );
    }

    /// The report, whether a wait was announced, whether the framework runs afterwards.
    fn device_id_after_a_pulled_cable(command: &str, stay_gone: bool) -> (Report, bool, bool) {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        target.install_app(FakeApp::new(CHAT, 7));
        target.disconnect_on(command, 1);
        if stay_gone {
            target.stay_gone();
        }
        let mut j = confirmed(&target, &backup);
        j.only = Some(vec![CategoryId::DeviceId]);
        let mut waited = false;
        let report = run_restore(j, &mut |e: &Event| {
            waited |= matches!(e, Event::Waiting { reason } if reason.contains("Plug it back in"));
        })
        .unwrap();
        (report, waited, target.framework_running())
    }

    #[test]
    fn a_black_screen_is_announced_and_explained() {
        let (report, waited, running) = device_id_after_a_pulled_cable("start", false);
        assert!(waited && running);
        assert_eq!(report.exit_code(), 0, "{report:?}");

        let (report, waited, running) = device_id_after_a_pulled_cable("start", true);
        assert!(waited && !running);
        assert_eq!(report.exit_code(), 1, "{report:?}");
        assert!(
            report.items[0]
                .warnings
                .iter()
                .any(|w| w.contains("run phonehop check")),
            "{report:?}"
        );
    }

    #[test]
    fn device_ids_that_may_be_missing_say_so() {
        let (report, _, running) = device_id_after_a_pulled_cable("stop", false);
        assert!(running);
        assert!(
            matches!(&report.items[0].outcome, Outcome::Failed { error } if error.contains("run the restore again")),
            "{report:?}"
        );
    }

    #[test]
    fn app_data_and_device_ids_need_confirmation() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let target = rooted_target();
        let mut j = confirmed(&target, &backup);
        j.confirm_app_data = false;
        j.confirm_device_id = false;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        for n in ["appdata:com.example.chat", "deviceid"] {
            let i = report.items.iter().find(|i| i.item == n).unwrap();
            assert!(
                matches!(&i.outcome, Outcome::Skipped { reason } if reason.contains("--yes")),
                "{i:?}"
            );
        }
        assert!(!target.log().iter().any(|c| c == "stop"));
    }

    #[test]
    fn play_protect_is_paused_only_when_asked_and_always_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let asked = rooted_target();
        asked.set_setting("global", PLAY_PROTECT_KEY, "1");
        let mut j = confirmed(&asked, &backup);
        j.pause_play_protect = true;
        run_restore(j, &mut |_: &Event| {}).unwrap();
        assert!(
            asked
                .log()
                .iter()
                .any(|c| c == &format!("settings put global {PLAY_PROTECT_KEY} 0"))
        );
        assert_eq!(
            asked.setting("global", PLAY_PROTECT_KEY).as_deref(),
            Some("1")
        );
        let not_asked = rooted_target().with_serial("OTHER");
        not_asked.set_setting("global", PLAY_PROTECT_KEY, "1");
        run_restore(confirmed(&not_asked, &backup), &mut |_: &Event| {}).unwrap();
        assert!(
            !not_asked
                .log()
                .iter()
                .any(|c| c.starts_with("settings put"))
        );
    }

    #[test]
    fn the_plan_says_what_will_happen_and_refuses_unknown_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = full_backup(tmp.path());
        let d = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
        let m: Manifest = d.read_json("manifest.json").unwrap();
        let target = rooted_target();
        let p = plan_restore(target.info(), &m, true, Some(&EVERYTHING[..]), None).unwrap();
        assert_eq!(
            (p.installs(), p.permission_apps(), p.data_apps()),
            (1, 1, 1)
        );
        assert!(!p.wifi.is_empty() && !p.deviceid.is_empty() && p.media.len() == 2);
        let unknown = ["com.not.there".to_string()];
        let err = plan_restore(target.info(), &m, true, None, Some(&unknown[..]));
        assert!(matches!(err, Err(Error::Usage(_))));
    }

    /// A plain backup of photos and one app whose manifest was then edited by hand: names
    /// read from a backup are untrusted input.
    fn edited_backup(dir: &Path, edit: impl FnOnce(&mut AppRecord)) -> PathBuf {
        let src = source_phone();
        src.install_app(store());
        src.install_app(
            FakeApp::new(CHAT, 7)
                .granted_now(&[CAMERA])
                .from_store("com.android.vending"),
        );
        let mut j = job(&src, dir);
        j.only = Some(vec![
            CategoryId::Photos,
            CategoryId::Apps,
            CategoryId::Permissions,
        ]);
        let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
        let path = backup.join("manifest.json");
        let mut m: Manifest = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut m.apps[0]);
        std::fs::write(&path, serde_json::to_vec_pretty(&m).unwrap()).unwrap();
        backup
    }

    fn plain_target() -> FakeDevice {
        let t = FakeDevice::android(35).with_root(RootMode::Adbd);
        t.install_app(store());
        t
    }

    #[test]
    fn an_invalid_package_name_in_a_backup_fails_its_items_and_reaches_no_command() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = edited_backup(tmp.path(), |a| a.package = "../../system\n;reboot".into());
        let target = plain_target();
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 2, "{report:?}");
        for c in ["apps:", "permissions:"] {
            let i = report
                .items
                .iter()
                .find(|i| i.item.starts_with(c))
                .unwrap_or_else(|| panic!("{c} {report:?}"));
            assert!(!i.item.contains('\n'), "{i:?}");
            assert!(
                matches!(&i.outcome, Outcome::Failed { error } if error.contains("not a valid Android package name")),
                "{i:?}"
            );
        }
        assert!(
            target
                .log()
                .iter()
                .all(|c| !c.contains("reboot") && !c.contains("../")),
            "{:?}",
            target.log()
        );
        assert!(
            target.exists(&format!("{R}/DCIM/Camera/a.jpg")),
            "the rest still runs"
        );
    }

    #[test]
    fn an_invalid_installer_in_a_backup_fails_the_app_and_reaches_no_command() {
        let tmp = tempfile::tempdir().unwrap();
        let backup = edited_backup(tmp.path(), |a| {
            a.installer = Some("com.android.vending --user 10".into())
        });
        let target = plain_target();
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 2, "{report:?}");
        let i = report
            .items
            .iter()
            .find(|i| i.item == "apps:com.example.chat")
            .unwrap();
        assert!(
            matches!(&i.outcome, Outcome::Failed { error } if error.contains("installer") && error.contains("not a valid Android package name")),
            "{i:?}"
        );
        assert!(target.app(CHAT).is_none());
        assert!(
            target
                .log()
                .iter()
                .all(|c| !c.contains("--user") && !c.contains(CHAT)),
            "{:?}",
            target.log()
        );
    }
}
