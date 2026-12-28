//! A backup, from the phone to a folder on the computer (spec §8.1).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::category::shared_storage::{AppMedia, list_app_media};
use crate::device::Device;
use crate::engine::RECONNECT_TIMEOUT;
use crate::engine::job_run::JobRun;
use crate::engine::selection::{nothing_to_do, root_helps, select};
use crate::format::header::FORMAT_VERSION;
use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::{BackupDir, BackupOptions, CategoryRecord, Manifest, PartInfo, Password};
use crate::journal::Journal;
use crate::model::capability::{backup_states, not_readable};
use crate::model::category::{APP_MEDIA_DIR, CategoryId};
use crate::model::event::{Event, EventSink, StepProgress};
use crate::model::report::Report;
use crate::stop::StopFlag;
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

mod apps;
mod device_id;
mod phone_data;
mod shared_storage;
mod wifi;

pub(in crate::engine) use apps::plan_backup;
pub(in crate::engine) use phone_data::{clean_up, expected};
pub(in crate::engine) use shared_storage::{FolderPlan, media_left_out, plan_folders};

/// Room kept on the computer's disk for the manifest, the checksums and the report. An app
/// takes about 4 KB there, a warning less than 1 KB.
pub const BACKUP_RESERVE_BYTES: u64 = 16 * 1024 * 1024;

pub fn disk_free(path: &Path) -> Result<u64> {
    Ok(fs4::available_space(path)?)
}

pub struct BackupJob<'a> {
    pub device: &'a dyn Device,
    pub dest_parent: PathBuf,
    pub only: Option<Vec<CategoryId>>,
    /// Packages to back up (None: every third-party app, and all app media).
    pub apps: Option<Vec<String>>,
    pub excludes: Vec<String>,
    pub level: i32,
    pub password: Option<Password>,
    pub split_bytes: u64,
    pub work_factor: Option<u8>,
    pub now: u64,
    pub reconnect_timeout: Duration,
    pub free_space: fn(&Path) -> Result<u64>,
    pub space_reserve: u64,
    pub journal: Journal,
    /// Set by the face to stop: the folder or app being read is thrown away.
    pub stop: StopFlag,
    /// Phones (serials) that do not say whether they are locked, as a wait before the job found
    /// out (`wait_for_phones`): they go by their storage at once.
    pub lock_unclear: Vec<String>,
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
            space_reserve: BACKUP_RESERVE_BYTES,
            journal: Journal::in_state_dir(),
            stop: StopFlag::default(),
            lock_unclear: Vec::new(),
        }
    }
}

/// A running backup: the job, its folder and the parts written so far.
struct BackupRun<'a, 's> {
    run: JobRun<'a, 's>,
    job: &'a BackupJob<'a>,
    dir: &'a BackupDir,
    parts: Vec<PartInfo>,
}

impl BackupRun<'_, '_> {
    /// Writes one part series, with the retries. The parts of a failed attempt are removed.
    fn write_series<T>(
        &mut self,
        item: &str,
        series: &str,
        category: CategoryId,
        bytes_total: u64,
        mut body: impl FnMut(&mut PartSeriesWriter, &mut dyn FnMut(u64)) -> Result<T>,
    ) -> Result<T> {
        self.write_series_steps(item, series, category, bytes_total, |w, step| {
            body(w, &mut |n| step(StepProgress::Bytes(n)))
        })
    }

    /// `write_series` for a step that counts entries instead of bytes.
    fn write_series_steps<T>(
        &mut self,
        item: &str,
        series: &str,
        category: CategoryId,
        bytes_total: u64,
        mut body: impl FnMut(&mut PartSeriesWriter, &mut dyn FnMut(StepProgress)) -> Result<T>,
    ) -> Result<T> {
        let (dir, job) = (self.dir, self.job);
        let (value, parts) = self.run.with_retry_steps(item, bytes_total, |step| {
            let spec = dir.part_spec(series, category, job.level, job.split_bytes);
            let mut w = PartSeriesWriter::new(spec);
            w.stops_on(job.stop.clone());
            let value = body(&mut w, step)?;
            Ok((value, w.finish()?))
        })?;
        self.parts.extend(parts);
        Ok(value)
    }
}

/// The items of those that have only one.
fn single_items(all: &[CategoryId], selected: &[CategoryId]) -> Vec<String> {
    all.iter()
        .filter(|c| selected.contains(c))
        .map(|c| c.id().to_string())
        .collect()
}

pub fn run_backup(job: BackupJob<'_>, sink: &mut dyn EventSink) -> Result<(PathBuf, Report)> {
    let dev = job.device;
    let info = dev.info().clone();
    let mut run = JobRun::new("backup", dev, &mut *sink, job.reconnect_timeout)
        .with_stop(job.stop.clone())
        .going_by_storage(&job.lock_unclear);
    let _phone = job.journal.lock_phone_for_job(&info.serial)?;
    run.recover(&job.journal)?;
    let (encrypted, only) = (job.password.is_some(), job.only.as_deref());
    let mut states = backup_states(&info, encrypted);
    let (mut selected, mut left_out) = select(&states, only);
    let with_root = backup_states(&info.with_root(), encrypted);
    run.works_on(selected.iter().copied());
    run.wait_for_ready_phone(root_helps(&with_root, only, &selected))?;
    let mut app_media = AppMedia::default();
    let mut refused = false;
    if selected.contains(&CategoryId::AppMedia) {
        match run.retry("", || list_app_media(dev)) {
            Ok(Some(found)) => app_media = found,
            // Worn-out storage, say: photos and apps have nothing to do with it.
            Err(e @ Error::Command { .. }) => app_media.unseen = Some(e.to_string()),
            Err(e) => return Err(e),
            Ok(None) => {
                refused = true;
                not_readable(&mut states, CategoryId::AppMedia);
                (selected, left_out) = select(&states, only);
            }
        }
    }
    let unclear = refused || app_media.unseen.is_some();
    if selected.is_empty() {
        return Err(nothing_to_do("back up", &left_out));
    }
    let named = job.apps.as_deref();
    let app_plan = run.retry("", || {
        apps::plan_backup(dev, &selected, named, &app_media.folders, unclear)
    })?;
    let expected = run.retry("", || phone_data::expected(dev, &selected))?;
    if selected.contains(&CategoryId::AppMedia) {
        left_out.extend(shared_storage::media_left_out(only, named, &app_media));
    }
    let mut app_media = app_media.folders;
    if let Some(named) = named {
        app_media.retain(|f| {
            let folder = |app: &String| format!("{APP_MEDIA_DIR}/{app}") == f.name;
            named.iter().any(folder)
        });
    }
    let FolderPlan {
        folders,
        idle_rules,
        excluded,
    } = run.retry("", || {
        shared_storage::plan_folders(dev, &selected, &app_media, &job.excludes)
    })?;
    left_out.extend(excluded);
    let total: u64 = folders.iter().map(|(t, _)| t.bytes).sum::<u64>() + app_plan.bytes();
    BackupDir::make_parent(&job.dest_parent)?;
    let needed = total.saturating_add(job.space_reserve);
    let available = (job.free_space)(&job.dest_parent)?;
    if available < needed {
        return Err(Error::NoSpace { needed, available });
    }
    let mut dir = BackupDir::create(&job.dest_parent, &info, job.now, job.password.clone())?;
    if let Some(wf) = job.work_factor {
        dir = dir.with_work_factor(wf);
    }
    let reserve = dir.reserve_space(job.space_reserve)?;
    let folder_items = folders.iter();
    let system = [CategoryId::Wifi, CategoryId::DeviceId];
    let items = single_items(&CategoryId::PHONE_DATA, &selected)
        .into_iter()
        .chain(folder_items.map(|(t, _)| t.category.folder_item(&t.name)))
        .chain(app_plan.items().into_iter().map(|(item, _)| item))
        .chain(single_items(&system, &selected))
        .collect();
    run.announce(items, total, left_out);
    for rule in idle_rules {
        run.notice(format!("the exclude rule `{rule}` left nothing out"));
    }

    // Contacts, calls, calendar and messages, then photos, files and app media, then apps, Wi-Fi
    // and device IDs (spec §8.1).
    let mut backup = BackupRun {
        run,
        job: &job,
        dir: &dir,
        parts: Vec::new(),
    };
    let copied = phone_data::backup_phone_data(&mut backup, &selected, &expected);
    shared_storage::backup_folders(&mut backup, &folders);
    let records = apps::backup_apps(&mut backup, &app_plan);
    if selected.contains(&CategoryId::Wifi) {
        wifi::backup_wifi(&mut backup);
    }
    if selected.contains(&CategoryId::DeviceId) {
        device_id::backup_device_ids(&mut backup, &app_plan);
    }
    let BackupRun { run, parts, .. } = backup;

    let categories = states
        .iter()
        .map(|s| {
            let included = selected.contains(&s.category);
            let copied = copied.get(&s.category);
            CategoryRecord {
                picture_messages: copied.and_then(|c| c.picture_messages),
                ..CategoryRecord::new(s.category, included, s.availability.reason())
                    .counting(copied.map(|c| c.count))
            }
        })
        .collect();
    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        created_at: utc_iso(job.now),
        tool_version: crate::VERSION.into(),
        source: info.clone(),
        categories,
        parts,
        options: BackupOptions {
            compression_level: job.level,
            excludes: job.excludes.clone(),
        },
        apps: records,
    };
    drop(reserve);
    let report = run.into_report();
    dir.finish(&manifest, &report)?;
    sink.emit(&Event::Finished {
        report: report.clone(),
        backup: Some(dir.root().display().to_string()),
        export: None,
    });
    Ok((dir.root().to_path_buf(), report))
}
