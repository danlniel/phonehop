//! How far the running job is, from its events.

use std::time::{Duration, Instant};

use phonehop_core::engine::{Event, Outcome};
use phonehop_core::model::category::CategoryId;

/// Speed and time left are said once this much time has passed…
pub const ENOUGH_TIME: Duration = Duration::from_secs(10);
/// …and this share of the bytes is done.
pub const ENOUGH_PERCENT: u64 = 1;
/// After this long without data, the screen says so.
pub const QUIET_AFTER: Duration = Duration::from_secs(30);
const LOG_LINES: usize = 200;

/// Items whose data is not in the job's bytes: permissions, Wi-Fi networks, device IDs, and
/// contacts, calls, events and messages, which are counted.
fn without_data(item: &str) -> bool {
    let category = item.split(':').next().and_then(CategoryId::from_id);
    category.is_some_and(|c| {
        matches!(
            c,
            CategoryId::Permissions | CategoryId::Wifi | CategoryId::DeviceId
        ) || CategoryId::PHONE_DATA.contains(&c)
    })
}

/// How far the running job is. The times are those of `Flow::tick`.
#[derive(Debug, Default)]
pub struct Progress {
    pub job: String,
    pub items: usize,
    pub finished: usize,
    pub total_bytes: u64,
    /// Bytes of the items that are finished.
    pub past_bytes: u64,
    pub item: String,
    pub item_done: u64,
    pub item_total: u64,
    /// How many contacts, calls, events or messages of the item are done, of how many.
    pub counted: Option<(u64, u64)>,
    /// The job has sent `Finished`.
    pub ended: bool,
    /// The items of the job that have not finished yet.
    pub unfinished: Vec<String>,
    /// The last lines worth reading: notices, waits, failures.
    pub log: Vec<String>,
    since: Option<Instant>,
    last_data: Option<Instant>,
}

impl Progress {
    pub fn done_bytes(&self) -> u64 {
        let done = self.past_bytes + self.item_done.min(self.item_total);
        done.min(self.total_bytes)
    }

    /// 0 to 100. It stays at 99 until the job has finished: its last steps take time too.
    pub fn percent(&self) -> u64 {
        if self.ended {
            return 100;
        }
        if self.data_done() {
            return 99;
        }
        let share = (self.done_bytes() * 100).checked_div(self.total_bytes);
        share.unwrap_or_else(|| self.percent_of_items()).min(99)
    }

    /// For a job without bytes, such as one of contacts and messages: by items, and by the
    /// counts within one.
    fn percent_of_items(&self) -> u64 {
        let (done, total) = self.counted.unwrap_or((0, 1));
        let of_item = (done * 100).checked_div(total).unwrap_or(0).min(100);
        (self.finished as u64 * 100 + of_item) / (self.items as u64).max(1)
    }

    /// The job had data to move, and none is left: the items still to come move none. An
    /// item that was skipped never brings the data it was counted with.
    fn data_done(&self) -> bool {
        self.total_bytes > 0
            && (self.done_bytes() >= self.total_bytes
                || self.unfinished.iter().all(|i| without_data(i)))
    }

    /// The number of the item that runs now, from 1.
    pub fn current(&self) -> usize {
        (self.finished + 1).min(self.items)
    }

    /// How long the job has run, once that and the bytes done are enough to guess from.
    fn enough(&self, now: Instant) -> Option<Duration> {
        let took = now.checked_duration_since(self.since?)?;
        let done = self.done_bytes();
        let enough =
            took >= ENOUGH_TIME && done > 0 && done * 100 >= self.total_bytes * ENOUGH_PERCENT;
        enough.then_some(took)
    }

    /// Bytes a second.
    pub fn rate(&self, now: Instant) -> Option<u64> {
        let took = self.enough(now)?;
        let rate = u128::from(self.done_bytes()) * 1000 / took.as_millis().max(1);
        u64::try_from(rate).ok().filter(|r| *r > 0)
    }

    pub fn left(&self, now: Instant) -> Option<Duration> {
        let rate = self.rate(now)?;
        let left = self.total_bytes - self.done_bytes();
        Some(Duration::from_secs(left.div_ceil(rate)))
    }

    /// What the job does while the bar waits at 99 %: None before that.
    pub fn last_steps(&self) -> Option<String> {
        let all_finished = self.items > 0 && self.unfinished.is_empty();
        if self.ended || self.job.is_empty() || !(self.data_done() || all_finished) {
            return None;
        }
        Some(if !self.unfinished.is_empty() {
            format!("Last steps: {}", self.unfinished.join(", "))
        } else if self.job == "backup" {
            "Last step: saving the list of what the backup holds".into()
        } else {
            "Last step: tidying up".into()
        })
    }

    /// How long no data has come, from `QUIET_AFTER` on.
    pub fn quiet(&self, now: Instant) -> Option<Duration> {
        let quiet = now.checked_duration_since(self.last_data?)?;
        (quiet >= QUIET_AFTER).then_some(quiet)
    }

    pub fn starting(now: Instant) -> Self {
        Progress {
            last_data: Some(now),
            ..Progress::default()
        }
    }

    pub fn event(&mut self, e: Event, now: Instant) {
        match e {
            Event::Started {
                job,
                items,
                total_bytes,
                ..
            } => {
                let log = std::mem::take(&mut self.log);
                *self = Progress {
                    items: items.len(),
                    unfinished: items,
                    total_bytes,
                    job,
                    log,
                    since: Some(now),
                    last_data: Some(now),
                    ..Progress::default()
                };
            }
            Event::ItemStarted { item, bytes_total } => {
                self.item = item;
                self.item_done = 0;
                self.item_total = bytes_total;
                self.counted = None;
                self.last_data = Some(now);
            }
            Event::Progress {
                bytes_done,
                bytes_total,
                ..
            } => {
                self.item_done = bytes_done;
                self.item_total = bytes_total;
                self.last_data = Some(now);
            }
            Event::Counted { done, total, .. } => {
                self.counted = Some((done, total));
                self.last_data = Some(now);
            }
            Event::Waiting { reason } => self.log.push(reason),
            Event::Notice { message } => self.log.push(message),
            Event::ItemFinished { report } => {
                self.finished = (self.finished + 1).min(self.items);
                self.unfinished.retain(|i| *i != report.item);
                if report.item == self.item {
                    self.past_bytes += self.item_total;
                    self.item_done = 0;
                    self.item_total = 0;
                    self.counted = None;
                }
                if let Outcome::Failed { error } = &report.outcome {
                    self.log.push(format!("{}: {error}", report.item));
                }
                self.last_data = Some(now);
            }
            // `Flow::message` takes it: the report is not part of the progress.
            Event::Finished { .. } => self.ended = true,
        }
        let extra = self.log.len().saturating_sub(LOG_LINES);
        self.log.drain(..extra);
    }
}
