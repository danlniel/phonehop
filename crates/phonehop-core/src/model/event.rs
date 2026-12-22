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

/// What an install tells its caller while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStep {
    /// So many more bytes were sent.
    Bytes(u64),
    /// The phone has everything and is taking its time; the text says what to do.
    Waiting(String),
}
