//! A running job: its items, its events, and the one retry after a pulled cable.

use std::time::Duration;

use crate::device::Device;
use crate::journal::{self, Journal};
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink, InstallStep};
use crate::model::phone::DeviceInfo;
use crate::model::report::{ItemReport, Outcome, Report, failed, not_reached};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
const PROGRESS_STEP: u64 = 1024 * 1024;

fn is_fatal(e: &Error) -> bool {
    matches!(
        e,
        Error::WrongPassword | Error::NoSpace { .. } | Error::DeviceGone(_)
    ) || matches!(e, Error::Io(io) if io.kind() == std::io::ErrorKind::StorageFull)
}

pub(crate) fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn device_label(info: &DeviceInfo) -> String {
    format!("{} ({})", info.display_name(), info.serial)
}

/// A running job: what its steps share.
pub(crate) struct JobRun<'a, 's> {
    job: &'static str,
    pub dev: &'a dyn Device,
    sink: &'s mut dyn EventSink,
    items: Vec<ItemReport>,
    stopped: Option<String>,
    reconnect_timeout: Duration,
    started_at: String,
}

impl<'a, 's> JobRun<'a, 's> {
    pub fn new(
        job: &'static str,
        dev: &'a dyn Device,
        sink: &'s mut dyn EventSink,
        reconnect_timeout: Duration,
    ) -> Self {
        JobRun {
            job,
            dev,
            sink,
            items: Vec::new(),
            stopped: None,
            reconnect_timeout,
            started_at: utc_iso(now_secs()),
        }
    }

    pub fn finish(&mut self, report: ItemReport) {
        self.sink.emit(&Event::ItemFinished {
            report: report.clone(),
        });
        self.items.push(report);
    }

    /// The start of the job as its events tell it: what it will do, and the items that are
    /// left out from the beginning.
    pub fn announce(&mut self, items: Vec<String>, total_bytes: u64, left_out: Vec<ItemReport>) {
        self.sink.emit(&Event::Started {
            job: self.job.into(),
            device: device_label(self.dev.info()),
            items,
            total_bytes,
        });
        for report in left_out {
            self.finish(report);
        }
    }

    /// Undoes what an earlier run left on this phone, and says so (spec §10).
    pub fn recover(&mut self, journal: &Journal) -> Result<()> {
        for message in journal::recover(self.dev, journal)? {
            self.notice(message);
        }
        Ok(())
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

    pub fn waiting(&mut self, reason: String) {
        self.sink.emit(&Event::Waiting { reason });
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

    /// No later item is started.
    pub fn stop(&mut self, reason: String) {
        self.stopped = Some(reason);
    }

    pub fn has_stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// Once the job has stopped, every later item is reported as not reached.
    pub fn stopped_before(&mut self, item: &str, category: CategoryId) -> bool {
        if self.stopped.is_none() {
            return false;
        }
        self.finish(not_reached(item, category));
        true
    }

    /// Like `stopped_before`, for photos and files: the report names those that were not
    /// reached, but no event does.
    pub fn stopped_before_folder(&mut self, item: &str, category: CategoryId) -> bool {
        if self.stopped.is_none() {
            return false;
        }
        self.items.push(not_reached(item, category));
        true
    }

    /// Runs one step, retrying it once from its start after a disconnect (spec §10).
    pub fn with_retry<T>(
        &mut self,
        item: &str,
        bytes_total: u64,
        mut body: impl FnMut(&mut dyn FnMut(u64)) -> Result<T>,
    ) -> Result<T> {
        self.with_retry_steps(item, bytes_total, |step| {
            body(&mut |n| step(InstallStep::Bytes(n)))
        })
    }

    /// `with_retry` for a step that may also wait for the user; said once, retry included.
    pub fn with_retry_steps<T>(
        &mut self,
        item: &str,
        bytes_total: u64,
        mut body: impl FnMut(&mut dyn FnMut(InstallStep)) -> Result<T>,
    ) -> Result<T> {
        let mut retried = false;
        let mut said_waiting = false;
        loop {
            let (mut done, mut shown) = (0u64, 0u64);
            let result = {
                let sink = &mut *self.sink;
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
                self.sink.emit(&Event::Progress {
                    item: item.to_string(),
                    bytes_done: done,
                    bytes_total,
                });
            }
            match result {
                Err(Error::DeviceGone(serial)) if !retried => {
                    retried = true;
                    self.sink.emit(&Event::Waiting {
                        reason: format!(
                            "Phone {serial} disconnected. Plug it back in; waiting up to {} seconds.",
                            self.reconnect_timeout.as_secs()
                        ),
                    });
                    // It fails only with `DeviceGone`, and that error stops the job.
                    self.dev.wait_until_back(self.reconnect_timeout)?;
                }
                other => return other,
            }
        }
    }

    pub fn into_report(self) -> Report {
        Report {
            job: self.job.into(),
            device: device_label(self.dev.info()),
            started_at: self.started_at,
            finished_at: utc_iso(now_secs()),
            stopped: self.stopped,
            items: self.items,
        }
    }
}
