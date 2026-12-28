//! What the worker is doing: what has to be known before a face ends.

use super::{Command, Message};

/// What the worker is doing, as far as leaving goes.
#[derive(Debug, Default)]
pub struct Work {
    /// Commands sent whose answer has not come: the list of phones may still be on its way
    /// when a load is asked for.
    unanswered: usize,
    /// One of them is a job, which changes phones. Listing phones and reading what they
    /// offer change nothing.
    job: bool,
}

/// How the screen ends when the user leaves.
#[derive(Debug, PartialEq, Eq)]
pub enum Leave {
    /// As usual.
    Now,
    /// At once, without waiting for the worker: it only reads.
    WithoutWaiting,
    /// At once, in the middle of a job: the next run cleans up on the phone.
    Hard,
}

impl Work {
    pub fn sent(&mut self, c: &Command) {
        if matches!(c, Command::Stop | Command::Quit) {
            return;
        }
        self.unanswered += 1;
        self.job |= matches!(c, Command::Start(_));
    }

    /// Each command gets one answer; a job's events come before its own.
    pub fn got(&mut self, m: &Message) {
        match m {
            Message::Job(_) => {}
            Message::Ended(_) => {
                self.unanswered = self.unanswered.saturating_sub(1);
                self.job = false;
            }
            Message::Phones(_) | Message::Loaded(_) => {
                self.unanswered = self.unanswered.saturating_sub(1);
            }
        }
    }

    pub fn leave(&self) -> Leave {
        if self.job {
            Leave::Hard
        } else if self.unanswered > 0 {
            Leave::WithoutWaiting
        } else {
            Leave::Now
        }
    }
}
