//! A running job: its items, its events, and the retries after a pulled cable.

use std::time::Duration;

use crate::device::Device;
use crate::device::framework::{LOST_PHONE, lock_unclear, wait_until_usable};
use crate::device::helper_process;
use crate::journal::{self, Journal};
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink, StepProgress};
use crate::model::phone::{DeviceInfo, RootMode};
use crate::model::report::{ItemReport, Outcome, Report};
use crate::stop::StopFlag;
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
const PROGRESS_STEP: u64 = 1024 * 1024;

/// A step that counts entries says so about this often.
const COUNTED_EVENTS: u64 = 200;

/// How often a step is tried when the phone is lost while it runs. Before each new try
/// phonehop waits for the phone.
pub(crate) const MAX_TRIES_PER_ITEM: u32 = 4;

pub(crate) fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

fn device_label(info: &DeviceInfo) -> String {
    format!("{} ({})", info.display_name(), info.serial)
}

/// Why a job stops when root answers only once the phone is ready: what it planned without
/// root would leave out what root can do.
pub(crate) const ROOT_ONLY_NOW: &str =
    "the phone gives root access only now that it is ready: run this again to use it";

/// Root that was not there when phonehop looked for it, as when the phone was opened: a root
/// app cannot answer before the first unlock.
pub(crate) fn root_only_now(dev: &dyn Device) -> Result<bool> {
    Ok(!dev.info().rooted()
        && (dev.root_answers(RootMode::Adbd)? || dev.root_answers(RootMode::Su)?))
}

/// Waits until `dev` can be used, and says why it waits to `sink`. `by_storage`: the phone is
/// known not to say whether it is locked. The answer says whether it waited, whether root is
/// gone, and whether phonehop went by the storage.
fn usable(
    dev: &dyn Device,
    phone: &str,
    with_root: bool,
    by_storage: bool,
    timeout: Duration,
    sink: &mut dyn EventSink,
) -> Result<crate::device::framework::Usable> {
    wait_until_usable(dev, phone, with_root, by_storage, timeout, &mut |reason| {
        sink.emit(&Event::Waiting { reason })
    })
}

/// A running job: what its steps share.
pub(crate) struct JobRun<'a, 's> {
    job: &'static str,
    pub dev: &'a dyn Device,
    /// The old phone of a transfer: it is only read. `dev` is the new one.
    pub peer: Option<&'a dyn Device>,
    sink: &'s mut dyn EventSink,
    items: Vec<ItemReport>,
    stopped: Option<String>,
    /// Set by the user: no later item starts.
    stop_flag: StopFlag,
    reconnect_timeout: Duration,
    /// Root on `dev`.
    root: Root,
    /// Root on `peer`, the old phone of a transfer: it is asked only for what is read with it.
    peer_root: Root,
    /// The phone was not ready when phonehop looked for root.
    waited_at_start: bool,
    /// Phones (serials) that do not say whether they are locked: each was given the full wait
    /// once, and said so; from then on their storage says it at once.
    lock_unclear: Vec<String>,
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
            peer: None,
            sink,
            items: Vec::new(),
            stopped: None,
            stop_flag: StopFlag::default(),
            reconnect_timeout,
            root: Root::NotNeeded,
            peer_root: Root::NotNeeded,
            waited_at_start: false,
            lock_unclear: Vec::new(),
            started_at: utc_iso(now_secs()),
        }
    }

    /// Phones that an earlier wait found do not say whether they are locked
    /// (`wait_for_phones`): they are not waited for again, nor is it said again.
    pub fn going_by_storage(mut self, serials: &[String]) -> Self {
        self.lock_unclear = serials.to_vec();
        self
    }

    /// The phones found so far that do not say whether they are locked.
    pub(crate) fn lock_unclear(&self) -> Vec<String> {
        self.lock_unclear.clone()
    }

    /// Whether this phone is known not to say its lock state; notes it when `now` says so.
    /// True when it is new.
    fn note_lock_unclear(&mut self, dev: &dyn Device, now: bool) -> bool {
        let serial = &dev.info().serial;
        let new = now && !self.lock_unclear.contains(serial);
        if new {
            self.lock_unclear.push(serial.clone());
        }
        new
    }

    fn goes_by_storage(&self, dev: &dyn Device) -> bool {
        self.lock_unclear.contains(&dev.info().serial)
    }

    /// The user's word to stop: looked at before each item.
    pub fn with_stop(mut self, flag: StopFlag) -> Self {
        self.stop_flag = flag;
        self
    }

    /// A transfer: `peer` is the old phone, which the job reads from.
    pub fn with_peer(mut self, peer: &'a dyn Device) -> Self {
        self.peer = Some(peer);
        self
    }

    /// The phone with this serial: the new one, or the old one of a transfer.
    fn phone(&self, serial: &str) -> &'a dyn Device {
        match self.peer {
            Some(peer) if peer.info().serial == serial => peer,
            _ => self.dev,
        }
    }

    /// Who the job is about: one phone, or the old and the new one of a transfer.
    fn label(&self) -> String {
        match self.peer {
            Some(peer) => format!(
                "{} to {}",
                device_label(peer.info()),
                device_label(self.dev.info())
            ),
            None => device_label(self.dev.info()),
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
            device: self.label(),
            items,
            total_bytes,
        });
        for report in left_out {
            self.finish(report);
        }
    }

    /// Undoes what an earlier run left on this phone, and says so (spec §10). A phone that
    /// is still starting or locked cannot put everything back.
    /// In a transfer both phones, the old one first; each notice then says which phone.
    pub fn recover(&mut self, journal: &Journal) -> Result<()> {
        let Some(peer) = self.peer else {
            return self.recover_phone(self.dev, journal, "");
        };
        let old = format!("Old phone {}: ", device_label(peer.info()));
        self.recover_phone(peer, journal, &old)?;
        let new = format!("New phone {}: ", device_label(self.dev.info()));
        self.recover_phone(self.dev, journal, &new)
    }

    fn recover_phone(&mut self, dev: &'a dyn Device, journal: &Journal, which: &str) -> Result<()> {
        if let Some(message) = journal::start_stopped_android(dev, journal)? {
            self.notice(format!("{which}{message}"));
        }
        if !journal.pending(&dev.info().serial)?.is_empty() {
            if std::ptr::addr_eq(dev, self.dev) {
                self.wait_for_ready_phone(false)?;
            } else {
                let (timeout, by_storage) = (self.reconnect_timeout, self.goes_by_storage(dev));
                let sink = &mut *self.sink;
                let usable = usable(dev, "old phone", false, by_storage, timeout, sink)?;
                if self.note_lock_unclear(dev, usable.lock_unclear) {
                    self.notice(format!("{}.", lock_unclear("the old phone")));
                }
            }
        }
        let mut undone = Vec::new();
        let limit = self.helper_limit();
        let open = self.with_retry_steps("", 0, |step| {
            journal::undo_pending(dev, journal, limit, &mut undone, &mut |why| {
                step(StepProgress::Waiting(format!("{which}{why}")));
            })
        });
        // Also when the phone was lost meanwhile: no later run says it.
        for message in undone {
            self.notice(format!("{which}{message}"));
        }
        for message in open? {
            self.notice(format!("{which}{message}"));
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
        self.stopped.is_some() || self.stop_flag.is_set()
    }

    /// Once the job has stopped, every later item is reported as not reached. Also when the
    /// user has stopped it since the last item.
    pub fn stopped_before(&mut self, item: &str, category: CategoryId) -> bool {
        if self.stop_flag.is_set() {
            self.stop(Error::Stopped.to_string());
        }
        if self.stopped.is_none() {
            return false;
        }
        self.finish(ItemReport::not_reached(item, category));
        true
    }

    /// Does `dev` need root for this? In a transfer it is the new phone, written as in a
    /// restore.
    fn needs_root(&self, category: CategoryId) -> bool {
        match self.job {
            "restore" | "transfer" => category.restore_needs_root(),
            _ => category.needs_root(),
        }
    }

    /// Does the old phone of a transfer need root for this? It is read as in a backup.
    fn peer_needs_root(&self, category: CategoryId) -> bool {
        self.peer.is_some() && category.needs_root()
    }

    /// The categories this job works on: whether it has to wait for root, too, and on which
    /// phone.
    pub fn works_on(&mut self, categories: impl IntoIterator<Item = CategoryId>) {
        for c in categories {
            if self.needs_root(c) {
                self.root = Root::Needed;
            }
            if self.peer_needs_root(c) {
                self.peer_root = Root::Needed;
            }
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
        self.waited_at_start |= self.peer_usable()?;
        if self.waited_at_start && root_helps && root_only_now(self.dev)? {
            return Err(Error::PhoneNotReady(ROOT_ONLY_NOW.into()));
        }
        Ok(())
    }

    /// A phone was not ready at once when the job looked at it.
    pub(crate) fn waited(&self) -> bool {
        self.waited_at_start
    }

    /// Ok(true): the phone was not ready at once.
    fn wait_until_usable(&mut self) -> Result<bool> {
        let by_storage = self.goes_by_storage(self.dev);
        let phone = if self.peer.is_some() {
            "new phone"
        } else {
            "phone"
        };
        let sink = &mut *self.sink;
        let usable = wait_until_usable(
            self.dev,
            phone,
            self.root == Root::Needed,
            by_storage,
            self.reconnect_timeout,
            &mut |reason| sink.emit(&Event::Waiting { reason }),
        )?;
        if self.note_lock_unclear(self.dev, usable.lock_unclear) {
            self.notice(format!("{}.", lock_unclear(&format!("the {phone}"))));
        }
        if usable.lacks_root {
            self.root = Root::Gone;
            self.notice(format!(
                "The {phone} gives no root access any more. What needs it fails; the rest goes on."
            ));
        }
        Ok(usable.waited)
    }

    /// The old phone of a transfer, as `wait_until_usable` does it for the new one. Ok(true):
    /// it was not ready at once.
    fn peer_usable(&mut self) -> Result<bool> {
        let Some(peer) = self.peer else {
            return Ok(false);
        };
        let with_root = self.peer_root == Root::Needed;
        let by_storage = self.goes_by_storage(peer);
        let usable = usable(
            peer,
            "old phone",
            with_root,
            by_storage,
            self.reconnect_timeout,
            &mut *self.sink,
        )?;
        if self.note_lock_unclear(peer, usable.lock_unclear) {
            self.notice(format!("{}.", lock_unclear("the old phone")));
        }
        if usable.lacks_root {
            self.peer_root = Root::Gone;
            self.notice(
                "The old phone gives no root access any more. What needs it fails; the rest goes on."
                    .into(),
            );
        }
        Ok(usable.waited)
    }

    /// After a lost phone: waits for it, then for the other phone of a transfer, which a hub
    /// or a restarted adb takes away too (spec §8.3), and for both to be usable.
    fn wait_until_back(&mut self, serial: &str) -> Result<()> {
        let lost = self.phone(serial);
        lost.wait_until_back(self.reconnect_timeout)?;
        if let Some(peer) = self.peer {
            let other = if std::ptr::addr_eq(lost, peer) {
                self.dev
            } else {
                peer
            };
            other.wait_until_back(self.reconnect_timeout)?;
        }
        self.wait_until_usable()?;
        self.peer_usable()?;
        Ok(())
    }

    /// How long a helper of an earlier run or try gets to end by itself.
    pub fn helper_limit(&self) -> Duration {
        helper_process::LIMIT.min(self.reconnect_timeout)
    }

    /// Before a step runs again: a phone that was lost may still write what it got.
    fn helpers_ended(&mut self) -> Result<()> {
        let limit = self.helper_limit();
        let phones = match self.peer {
            None => vec![(self.dev, "phone")],
            Some(peer) => vec![(self.dev, "new phone"), (peer, "old phone")],
        };
        for (dev, phone) in phones {
            let sink = &mut *self.sink;
            let ended = helper_process::wait_for_end(dev, phone, limit, &mut |reason| {
                sink.emit(&Event::Waiting { reason });
            })?;
            if let Some(message) = ended {
                self.notice(message);
            }
        }
        Ok(())
    }

    /// Why this item (`appdata:com.example.chat`) cannot work: root is gone on a phone it
    /// needs it on.
    fn lacks_root(&self, item: &str) -> Option<&'static str> {
        let category = item.split(':').next().and_then(CategoryId::from_id)?;
        if self.peer_root == Root::Gone && self.peer_needs_root(category) {
            return Some("the old phone gives no root access any more since it was restarted");
        }
        if self.root == Root::Gone && self.needs_root(category) {
            return Some(match self.peer {
                Some(_) => "the new phone gives no root access any more since it was restarted",
                None => "the phone gives no root access any more since it was restarted",
            });
        }
        None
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
            if let Some(why) = self.lacks_root(item) {
                return Err(Error::Phone(why.into()));
            }
            let (mut done, mut shown, mut counted) = (0u64, 0u64, 0u64);
            let ready = if tries > 1 {
                self.helpers_ended()
            } else {
                Ok(())
            };
            let result = ready.and_then(|()| {
                let sink = &mut *self.sink;
                body(&mut |step| {
                    let n = match step {
                        StepProgress::Bytes(n) => n,
                        StepProgress::Count { done, total } => {
                            let step = (total / COUNTED_EVENTS).max(1);
                            if done > counted && (done == total || done >= counted + step) {
                                counted = done;
                                let item = item.to_string();
                                sink.emit(&Event::Counted { item, done, total });
                            }
                            return;
                        }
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
            });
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
                    self.wait_until_back(&serial)?;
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
            device: self.label(),
            started_at: self.started_at,
            finished_at: utc_iso(now_secs()),
            stopped: self.stopped,
            items: self.items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
    use crate::journal::Change;

    /// An old and a new phone of a transfer.
    fn phones() -> (FakeDevice, FakeDevice) {
        let old = FakeDevice::android(30).with_serial("OLD01");
        let new = FakeDevice::android(35).with_serial("NEW01");
        (old, new)
    }

    fn waits(events: &[Event]) -> Vec<String> {
        let waits = events.iter().filter_map(|e| match e {
            Event::Waiting { reason } => Some(reason.clone()),
            _ => None,
        });
        waits.collect()
    }

    /// The old phone went away: phonehop names it, says to unlock it (a locked phone with
    /// USB Protection does not connect again), waits for it and tries the step again.
    #[test]
    fn the_phone_that_went_is_named_and_waited_for() {
        let (old, new) = phones();
        let mut events = Vec::new();
        let mut sink = |e: &Event| events.push(e.clone());
        let timeout = Duration::from_millis(10);
        let mut run = JobRun::new("transfer", &new, &mut sink, timeout).with_peer(&old);
        let mut tries = 0;
        let result = run.retry("photos:DCIM", || {
            tries += 1;
            match tries {
                1 => Err(Error::DeviceGone("OLD01".into())),
                _ => Ok(()),
            }
        });
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(tries, 2);
        drop(run);
        let waits = waits(&events);
        assert_eq!(waits.len(), 1, "{waits:?}");
        assert!(waits[0].contains("phone OLD01"), "{waits:?}");
        assert!(waits[0].contains("unlock the phone"), "{waits:?}");
    }

    /// A phone that stays away ends the step with its own serial, whichever it is.
    #[test]
    fn a_phone_that_stays_away_is_the_one_in_the_error() {
        for gone in ["OLD01", "NEW01"] {
            let (old, new) = phones();
            if gone == "OLD01" {
                old.stay_gone()
            } else {
                new.stay_gone()
            }
            let mut sink = |_: &Event| {};
            let timeout = Duration::from_millis(10);
            let mut run = JobRun::new("transfer", &new, &mut sink, timeout).with_peer(&old);
            let result = run.retry("x", || Err::<(), _>(Error::DeviceGone(gone.into())));
            assert!(
                matches!(&result, Err(Error::DeviceGone(s)) if s == gone),
                "{result:?}"
            );
        }
    }

    #[test]
    fn a_step_that_counts_says_so_about_200_times_and_at_its_end() {
        let dev = FakeDevice::android(34);
        let mut seen = Vec::new();
        let mut sink = |e: &Event| {
            if let Event::Counted { item, done, total } = e {
                assert_eq!((item.as_str(), *total), ("messages", 10_000));
                seen.push(*done);
            }
        };
        let mut run = JobRun::new("backup", &dev, &mut sink, Duration::ZERO);
        run.with_retry_steps("messages", 0, |step| {
            (1..=10_000).for_each(|done| {
                step(StepProgress::Count {
                    done,
                    total: 10_000,
                })
            });
            Ok(())
        })
        .unwrap();
        drop(run);
        assert!((190..=210).contains(&seen.len()), "{}", seen.len());
        assert_eq!(seen.last(), Some(&10_000));
    }

    /// A few entries: each is said once. So is the end, also when a step says it again.
    #[test]
    fn a_step_that_counts_few_entries_says_each_once() {
        let dev = FakeDevice::android(34);
        let mut seen = Vec::new();
        let mut sink = |e: &Event| {
            if let Event::Counted { done, .. } = e {
                seen.push(*done);
            }
        };
        let mut run = JobRun::new("backup", &dev, &mut sink, Duration::ZERO);
        run.with_retry_steps("contacts", 0, |step| {
            for done in [1, 2, 3, 3] {
                step(StepProgress::Count { done, total: 3 });
            }
            Ok(())
        })
        .unwrap();
        drop(run);
        assert_eq!(seen, [1, 2, 3]);
    }

    /// What earlier runs left open on either phone is undone before a transfer starts, and
    /// the notices say which phone it was.
    #[test]
    fn both_phones_are_put_right_first() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let (old, new) = phones();
        for dev in [&old, &new] {
            let change = Change::Setting {
                namespace: "global".into(),
                key: "verifier_verify_adb_installs".into(),
                old: Some("1".into()),
            };
            journal.record(&dev.info().serial, change).unwrap();
        }
        let mut events = Vec::new();
        let mut sink = |e: &Event| events.push(e.clone());
        let timeout = Duration::from_millis(10);
        let mut run = JobRun::new("transfer", &new, &mut sink, timeout).with_peer(&old);
        run.recover(&journal).unwrap();
        let report = run.into_report();
        for serial in ["OLD01", "NEW01"] {
            assert!(journal.pending(serial).unwrap().is_empty(), "{serial}");
        }
        let notices: Vec<&String> = events
            .iter()
            .filter_map(|e| match e {
                Event::Notice { message } => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(
            notices[0].starts_with("Old phone Google Pixel 7 (OLD01): "),
            "{notices:?}"
        );
        assert!(
            notices[1].starts_with("New phone Google Pixel 7 (NEW01): "),
            "{notices:?}"
        );
        assert_eq!(
            report.device,
            "Google Pixel 7 (OLD01) to Google Pixel 7 (NEW01)"
        );
    }
}
