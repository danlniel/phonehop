//! What a running job tells its face.

use serde::Serialize;

use super::report::{ItemReport, Report};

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
    /// The progress of contacts, calls, events and messages: their bytes say little.
    Counted {
        item: String,
        done: u64,
        total: u64,
    },
    Waiting {
        reason: String,
    },
    /// Something the user should know that is not an item, e.g. an undone earlier change.
    Notice {
        message: String,
    },
    ItemFinished {
        report: ItemReport,
    },
    Finished {
        report: Report,
        backup: Option<String>,
        /// The folder that an export made.
        #[serde(skip_serializing_if = "Option::is_none")]
        export: Option<String>,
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

/// What a step tells the running job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepProgress {
    /// So many more bytes were sent.
    Bytes(u64),
    /// So many entries are done, of so many (0: not known).
    Count { done: u64, total: u64 },
    /// The phone has everything and is taking its time; the text says what to do.
    Waiting(String),
}
