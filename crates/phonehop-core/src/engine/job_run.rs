//! A running job: its items, its events, and the retries after a pulled cable.

use std::time::Duration;

use crate::device::Device;
use crate::device::framework::{LOCK_UNCLEAR, LOST_PHONE, wait_until_usable};
use crate::journal::{self, Journal};
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink, StepProgress};
use crate::model::phone::{DeviceInfo, RootMode};
use crate::model::report::{ItemReport, Outcome, Report};
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
const PROGRESS_STEP: u64 = 1024 * 1024;

/// How often a step is tried when the phone is lost while it runs. Before each new try
/// phonehop waits for the phone.
pub(crate) const MAX_TRIES_PER_ITEM: u32 = 4;

pub(crate) fn megabytes(bytes: u64) -> String {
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
    root: Root,
    /// The phone was not ready when phonehop looked for root.
    waited_at_start: bool,
    said_lock_unclear: bool,
    started_at: String,
}

/// Root, as this job sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Root {
    NotNeeded,
    Needed,
    /// It was needed, and did not come back after a restart.
    Gone,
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
            root: Root::NotNeeded,
            waited_at_start: false,
            said_lock_unclear: false,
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

    /// Undoes what an earlier run left on this phone, and says so (spec §10). A phone that
    /// is still starting or locked cannot put everything back.
    pub fn recover(&mut self, journal: &Journal) -> Result<()> {
        let dev = self.dev;
        if let Some(message) = journal::start_stopped_android(dev, journal)? {
            self.notice(message);
        }
        if !journal.pending(&dev.info().serial)?.is_empty() {
            self.wait_for_ready_phone(false)?;
        }
        let mut undone = Vec::new();
        let open = self.retry("", || journal::undo_pending(dev, journal, &mut undone));
        // Also when the phone was lost meanwhile: no later run says it.
        for message in undone {
            self.notice(message);
        }
        for message in open? {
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
        if e.ends_job() {
            self.stop(e.to_string());
        }
        self.finish(ItemReport {
            warnings,
            ..ItemReport::failed(item, category, e)
        });
    }

    /// No later item is started. The first reason is the one the user gets.
    pub fn stop(&mut self, reason: String) {
        self.stopped.get_or_insert(reason);
    }

    pub fn has_stopped(&self) -> bool {
        self.stopped.is_some()
    }

    /// Once the job has stopped, every later item is reported as not reached.
    pub fn stopped_before(&mut self, item: &str, category: CategoryId) -> bool {
        if self.stopped.is_none() {
            return false;
        }
        self.finish(ItemReport::not_reached(item, category));
        true
    }

    fn needs_root(&self, category: CategoryId) -> bool {
        if self.job == "restore" {
            category.restore_needs_root()
        } else {
            category.needs_root()
        }
    }

    /// The categories this job works on: whether it has to wait for root, too.
    pub fn works_on(&mut self, categories: impl IntoIterator<Item = CategoryId>) {
        if categories.into_iter().any(|c| self.needs_root(c)) {
            self.root = Root::Needed;
        }
    }

    /// Before the job does anything: a phone that is still starting or locked would look
    /// like an empty one. `root_helps`: something is left out only because root did not answer,
    /// and before the unlock a root app cannot.
    pub fn wait_for_ready_phone(&mut self, root_helps: bool) -> Result<()> {
        self.wait_and_look_for_root(root_helps)
            .map_err(|e| match e {
                Error::PhoneNotReady(why) => {
                    Error::PhoneNotReady(format!("{why}. Nothing was copied."))
                }
                e => e,
            })
    }

    fn wait_and_look_for_root(&mut self, root_helps: bool) -> Result<()> {
        self.waited_at_start |= self.wait_until_usable()?;
        if self.waited_at_start && root_helps && self.finds_root()? {
            return Err(Error::PhoneNotReady(
                "the phone gives root access only now that it is ready: run this again to use it"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Root that was not there when phonehop looked for it.
    fn finds_root(&self) -> Result<bool> {
        Ok(!self.dev.info().rooted()
            && (self.dev.root_answers(RootMode::Adbd)? || self.dev.root_answers(RootMode::Su)?))
    }

    /// Ok(true): the phone was not ready at once.
    fn wait_until_usable(&mut self) -> Result<bool> {
        let sink = &mut *self.sink;
        let usable = wait_until_usable(
            self.dev,
            self.root == Root::Needed,
            self.reconnect_timeout,
            &mut |reason| sink.emit(&Event::Waiting { reason }),
        )?;
        if usable.lock_unclear && !std::mem::replace(&mut self.said_lock_unclear, true) {
            self.notice(format!("{LOCK_UNCLEAR}."));
        }
        if usable.lacks_root {
            self.root = Root::Gone;
            self.notice(
                "The phone gives no root access any more. What needs it fails; the rest goes on."
                    .into(),
            );
        }
        Ok(usable.waited)
    }

    /// This item (`appdata:com.example.chat`) cannot work, because root is gone.
    fn lacks_root(&self, item: &str) -> bool {
        let category = item.split(':').next().and_then(CategoryId::from_id);
        self.root == Root::Gone && category.is_some_and(|c| self.needs_root(c))
    }

    /// Runs a short step of an item (or of the whole job), with the same retries as a copy.
    /// It must do no harm when it runs twice: the phone may have done it before it was lost.
    pub fn retry<T>(&mut self, item: &str, mut body: impl FnMut() -> Result<T>) -> Result<T> {
        self.with_retry(item, 0, |_| body())
    }

    /// Runs one step. After a disconnect it waits for the phone and runs the step again from
    /// its start (spec §10), `MAX_TRIES_PER_ITEM` times in all.
    pub fn with_retry<T>(
        &mut self,
        item: &str,
        bytes_total: u64,
        mut body: impl FnMut(&mut dyn FnMut(u64)) -> Result<T>,
    ) -> Result<T> {
        self.with_retry_steps(item, bytes_total, |step| {
            body(&mut |n| step(StepProgress::Bytes(n)))
        })
    }

    /// `with_retry` for a step that may also wait for the user; said once, retries included.
    /// Also a step whose failure is only a note stops the job when no later one could work.
    pub fn with_retry_steps<T>(
        &mut self,
        item: &str,
        bytes_total: u64,
        body: impl FnMut(&mut dyn FnMut(StepProgress)) -> Result<T>,
    ) -> Result<T> {
        let result = self.try_steps(item, bytes_total, body);
        if let Some(e) = result.as_ref().err().filter(|e| e.ends_job()) {
            self.stop(e.to_string());
        }
        result
    }

    fn try_steps<T>(
        &mut self,
        item: &str,
        bytes_total: u64,
        mut body: impl FnMut(&mut dyn FnMut(StepProgress)) -> Result<T>,
    ) -> Result<T> {
        let mut tries = 1;
        let mut said_waiting = false;
        loop {
            if self.lacks_root(item) {
                return Err(Error::Phone(
                    "the phone gives no root access any more since it was restarted".into(),
                ));
            }
            let (mut done, mut shown) = (0u64, 0u64);
            let result = {
                let sink = &mut *self.sink;
                body(&mut |step| {
                    let n = match step {
                        StepProgress::Bytes(n) => n,
                        StepProgress::Waiting(reason) => {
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
                // Nobody waits for a phone that the job has given up.
                Err(e @ Error::DeviceGone(_)) if self.has_stopped() => return Err(e),
                Err(Error::DeviceGone(serial)) if tries < MAX_TRIES_PER_ITEM => {
                    tries += 1;
                    self.waiting(format!(
                        "The connection to phone {serial} was lost. {LOST_PHONE} Waiting up to {} seconds. Then try {tries} of {MAX_TRIES_PER_ITEM}.",
                        self.reconnect_timeout.as_secs()
                    ));
                    self.dev.wait_until_back(self.reconnect_timeout)?;
                    self.wait_until_usable()?;
                    self.notice(format!(
                        "The phone is back; phonehop goes on with try {tries} of {MAX_TRIES_PER_ITEM}."
                    ));
                }
                Err(Error::DeviceGone(serial)) => {
                    self.stop(format!(
                        "phone {serial} was disconnected {MAX_TRIES_PER_ITEM} times during the same step: check the cable and the port, then run this again"
                    ));
                    return Err(Error::DeviceGone(serial));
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
