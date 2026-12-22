//! A backup, from the phone to a folder on the computer (spec §8.1).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::category::shared_storage::{self, PhoneSkips, TopEntry};
use crate::device::Device;
use crate::engine::RECONNECT_TIMEOUT;
use crate::engine::job_run::{Ctx, PROGRESS_STEP, device_label, is_fatal, mb};
use crate::engine::selection::{nothing_to_do, select};
use crate::format::header::FORMAT_VERSION;
use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::{BackupDir, BackupOptions, CategoryRecord, Manifest, PartInfo, Password};
use crate::journal::{self, Journal};
use crate::model::capability::backup_states;
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink};
use crate::model::report::{ItemReport, Outcome, Report, failed, not_reached};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

mod apps;
mod device_id;
mod wifi;

pub fn disk_free(path: &Path) -> Result<u64> {
    Ok(fs4::available_space(path)?)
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

fn system_items(selected: &[CategoryId]) -> Vec<String> {
    [CategoryId::Wifi, CategoryId::DeviceId]
        .into_iter()
        .filter(|c| selected.contains(c))
        .map(|c| c.id().to_string())
        .collect()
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
            .chain(system_items(&selected))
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
    if selected.contains(&CategoryId::Wifi) {
        wifi::backup_wifi(&mut ctx, &dir, &job, &mut parts);
    }
    if selected.contains(&CategoryId::DeviceId) {
        device_id::backup_device_ids(&mut ctx, &dir, &job, &app_plan, &mut parts);
    }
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
