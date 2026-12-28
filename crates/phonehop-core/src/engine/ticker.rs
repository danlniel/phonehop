//! The progress events of one step.

use crate::model::event::{Event, EventSink, StepProgress};

/// Progress events go out once per this many bytes: about 10 000 for a 10 GB job, not one
/// per read (`--json` prints every event).
const PROGRESS_STEP: u64 = 1024 * 1024;

/// A step that counts entries says so about this often.
const COUNTED_EVENTS: u64 = 200;

pub(crate) struct Ticker<'a> {
    item: &'a str,
    bytes_total: u64,
    done: u64,
    shown: u64,
    counted: u64,
}

impl<'a> Ticker<'a> {
    pub fn new(item: &'a str, bytes_total: u64) -> Self {
        Ticker {
            item,
            bytes_total,
            done: 0,
            shown: 0,
            counted: 0,
        }
    }

    pub fn tell(&mut self, step: StepProgress, sink: &mut dyn EventSink) {
        match step {
            StepProgress::Bytes(n) => {
                self.done += n;
                if self.done - self.shown >= PROGRESS_STEP {
                    self.show(sink);
                }
            }
            StepProgress::Count { done, total } => {
                let step = (total / COUNTED_EVENTS).max(1);
                if done > self.counted && (done == total || done >= self.counted + step) {
                    self.counted = done;
                    let item = self.item.to_string();
                    sink.emit(&Event::Counted { item, done, total });
                }
            }
            StepProgress::Waiting(reason) => sink.emit(&Event::Waiting { reason }),
        }
    }

    /// The rest that was too little for an event of its own.
    pub fn end(&mut self, sink: &mut dyn EventSink) {
        if self.done > self.shown {
            self.show(sink);
        }
    }

    fn show(&mut self, sink: &mut dyn EventSink) {
        self.shown = self.done;
        sink.emit(&Event::Progress {
            item: self.item.to_string(),
            bytes_done: self.done,
            bytes_total: self.bytes_total,
        });
    }
}
