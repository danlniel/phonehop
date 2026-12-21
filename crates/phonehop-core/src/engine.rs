//! Jobs: plan → run → events → report. Faces only build jobs and render events.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::capability::{Availability, CategoryId, CategoryState, Reason, backup_states};
use crate::category::media::{self, TopEntry};
use crate::device::{Device, DeviceInfo};
use crate::format::header::FORMAT_VERSION;
use crate::format::manifest::{BackupOptions, CategoryRecord, Manifest};
use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::{BackupDir, PartInfo, Password};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(120);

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

pub(crate) fn not_reached(item: &str, category: CategoryId) -> ItemReport {
    ItemReport {
        item: item.into(),
        category,
        outcome: Outcome::Skipped {
            reason: "the job stopped before this item".into(),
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
            _ => i.item.clone(),
        })
        .collect();
    Error::Usage(format!("Nothing to {verb}. {}", why.join("; ")))
}

pub struct BackupJob<'a> {
    pub device: &'a dyn Device,
    pub dest_parent: PathBuf,
    pub only: Option<Vec<CategoryId>>,
    pub excludes: Vec<String>,
    pub level: i32,
    pub password: Option<Password>,
    pub split_bytes: u64,
    pub work_factor: Option<u8>,
    pub now: u64,
    pub reconnect_timeout: Duration,
    pub free_space: fn(&Path) -> Result<u64>,
}

impl<'a> BackupJob<'a> {
    pub fn new(device: &'a dyn Device, dest_parent: PathBuf) -> Self {
        BackupJob {
            device,
            dest_parent,
            only: None,
            excludes: Vec::new(),
            level: 3,
            password: None,
            split_bytes: DEFAULT_SPLIT_BYTES,
            work_factor: None,
            now: now_secs(),
            reconnect_timeout: RECONNECT_TIMEOUT,
            free_space: disk_free,
        }
    }
}

fn item_name(top: &TopEntry) -> String {
    format!("{}:{}", top.category.id(), top.name)
}

pub fn run_backup(job: BackupJob<'_>, sink: &mut dyn EventSink) -> Result<(PathBuf, Report)> {
    let dev = job.device;
    let info = dev.info().clone();
    let started_at = utc_iso(now_secs());
    let states = backup_states(&info);
    let (selected, mut items) = select(&states, job.only.as_deref());
    if selected.is_empty() {
        return Err(nothing_to_do("back up", &items));
    }
    let tops: Vec<TopEntry> = media::scan(dev)?
        .into_iter()
        .filter(|t| selected.contains(&t.category))
        .collect();
    let total: u64 = tops.iter().map(|t| t.bytes).sum();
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
        items: tops.iter().map(item_name).collect(),
        total_bytes: total,
    });
    for it in &items {
        sink.emit(&Event::ItemFinished { report: it.clone() });
    }

    let mut parts: Vec<PartInfo> = Vec::new();
    let mut stopped: Option<String> = None;
    for top in &tops {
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
            let mut done = 0u64;
            let result = media::backup_series(dev, top, &mut writer, &job.excludes, &mut |n| {
                done += n;
                sink.emit(&Event::Progress {
                    item: item.clone(),
                    bytes_done: done,
                    bytes_total: top.bytes,
                });
            });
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

    let categories = states
        .iter()
        .map(|s| CategoryRecord {
            category: s.category,
            included: selected.contains(&s.category),
            reason: s.availability.reason(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::STORAGE_ROOT as R;
    use crate::device::fake::FakeDevice;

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
        let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
        assert_eq!(names, vec!["photos:DCIM", "files:Download"]);
        assert!(
            report
                .items
                .iter()
                .all(|i| matches!(i.outcome, Outcome::Done { .. }))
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
                cmd.starts_with("ls ") || cmd.starts_with("du ") || cmd.starts_with("tar -c"),
                "backup must only read: {cmd}"
            );
        }
    }

    #[test]
    fn nothing_selectable_is_a_usage_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Apps]);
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
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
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
        assert!(matches!(report.items[0].outcome, Outcome::Failed { .. }));
        assert!(matches!(report.items[1].outcome, Outcome::Skipped { .. }));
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
}
