//! Stopping a job on the user's word (spec §6.6). A face sets the flag; the job looks at it
//! between two items, in photos, files and app media between two files, and in contacts, calls,
//! events and messages between two entries. An export looks at it between two files and between
//! two kinds of data.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn stop(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_sees_the_stop() {
        let flag = StopFlag::default();
        let seen = flag.clone();
        assert!(!seen.is_set());
        flag.stop();
        assert!(seen.is_set());
    }
}
