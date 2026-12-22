//! A running job: its items, its events, and the one retry after a pulled cable.

use std::time::Duration;

use crate::device::Device;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::{BackupDir, PartInfo};
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink, InstallStep};
use crate::model::phone::DeviceInfo;
use crate::model::report::{ItemReport, Outcome, failed, not_reached};
use crate::{Error, Result};

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
pub const PROGRESS_STEP: u64 = 1024 * 1024;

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
