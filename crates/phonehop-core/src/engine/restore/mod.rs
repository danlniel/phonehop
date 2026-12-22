//! A restore, from a backup folder to a phone (spec §8.2).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::category::shared_storage::{self, Conflict};
use crate::device::Device;
use crate::device::storage::{RESTORE_RESERVE_BYTES, free_space, free_space_if_told};
use crate::engine::RECONNECT_TIMEOUT;
use crate::engine::job_run::{Ctx, PROGRESS_STEP, device_label, is_fatal, mb};
use crate::engine::restore::plan::{RestorePlan, plan_restore};
use crate::engine::selection::nothing_to_do;
use crate::format::{BackupDir, Password};
use crate::journal::{self, Change, Journal, RestoreLog};
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink};
use crate::model::report::{ItemReport, Outcome, Report, failed, not_reached};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

mod app_data;
mod apps;
mod device_id;
mod permissions;
pub(super) mod plan;
mod wifi;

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

fn system_items(plan: &RestorePlan) -> Vec<String> {
    let mut v = Vec::new();
    if !plan.wifi.is_empty() {
        v.push("wifi".to_string());
    }
    if !plan.deviceid.is_empty() {
        v.push("deviceid".to_string());
    }
    v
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
    let manifest = dir.manifest()?;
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
            .chain(system_items(&plan))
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
    // An older app that stays on the phone because its update failed may be someone else's.
    let mut not_updated: BTreeSet<String> = BTreeSet::new();
    if let Some(mut installed) = apps::installed_apps(&mut ctx, &plan) {
        not_updated = apps::restore_apps(&mut ctx, &dir, &job, &plan, &mut installed);
        permissions::restore_permissions(&mut ctx, &plan, &installed, &not_updated);
        app_data::restore_app_data(&mut ctx, &dir, &job, &plan, &installed);
    }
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
                dir.series(parts),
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
    wifi::restore_wifi(&mut ctx, &dir, &plan);
    device_id::restore_device_ids(&mut ctx, &dir, &job, &plan, &not_updated);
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
