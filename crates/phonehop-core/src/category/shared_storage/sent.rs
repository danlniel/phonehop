//! What one job sent to one folder of shared storage, over all its tries: what a later try
//! need not send again, and whether everything arrived.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::find_files;
use crate::Result;
use crate::category::phone_tar::{SizeCheck, check_sizes};
use crate::device::{Device, STORAGE_ROOT};

struct SentFile {
    path: String,
    size: u64,
    mtime: u64,
}

#[derive(Default)]
pub struct SentFiles {
    /// By `storage_key`.
    files: BTreeMap<String, SentFile>,
    /// The folder before this try, size and time by `storage_key`; empty in the first try.
    on_phone: HashMap<String, (u64, u64)>,
    /// Files that may be cut short on the phone.
    cut_short: BTreeSet<String>,
    writing: Option<String>,
}

impl SentFiles {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn cut_short(&self) -> &BTreeSet<String> {
        &self.cut_short
    }

    /// The files of the phone's folder; None when nothing was sent there.
    fn listing(&self, dev: &dyn Device) -> Result<Option<HashMap<String, (u64, u64)>>> {
        let Some(any) = self.files.values().next() else {
            return Ok(None);
        };
        let top = any.path.split('/').next().unwrap_or_default();
        Ok(Some(find_files(dev, top)?.unwrap_or_default()))
    }

    /// Before each try: what did the earlier ones leave on the phone?
    pub(super) fn look_again(&mut self, dev: &dyn Device) -> Result<()> {
        let Some(on_phone) = self.listing(dev)? else {
            return Ok(());
        };
        // No write of ours leaves more than was sent: a larger file is somebody else's, and
        // ours did not arrive.
        self.files
            .retain(|key, f| on_phone.get(key).is_none_or(|there| there.0 <= f.size));
        self.on_phone = on_phone;
        self.writing = None;
        self.cut_short = self
            .files
            .iter()
            .filter(|(key, f)| {
                let there = self.on_phone.get(*key);
                there.is_some_and(|there| *there != (f.size, f.mtime))
            })
            .map(|(_, f)| f.path.clone())
            .collect();
        Ok(())
    }

    /// Did an earlier try of this job write this file whole? The time tells: tar sets it
    /// after the last byte.
    pub(super) fn is_whole(&self, key: &str, size: u64, mtime: u64) -> bool {
        self.files.contains_key(key) && self.on_phone.get(key) == Some(&(size, mtime))
    }

    /// A file that appeared since the job began and is not this job's.
    pub(super) fn new_on_phone(&self, key: &str) -> Option<(u64, u64)> {
        if self.files.contains_key(key) {
            return None;
        }
        self.on_phone.get(key).copied()
    }

    /// This file is sent next; the one before it was sent whole.
    pub(super) fn write(&mut self, key: String, path: &str, size: u64, mtime: u64) {
        self.written();
        self.cut_short.insert(path.to_string());
        self.writing = Some(path.to_string());
        let path = path.to_string();
        self.files.insert(key, SentFile { path, size, mtime });
    }

    pub(super) fn written(&mut self) {
        if let Some(path) = self.writing.take() {
            self.cut_short.remove(&path);
        }
    }

    /// Does every file have its size on the phone?
    pub fn check(&self, dev: &dyn Device) -> Result<SizeCheck> {
        let Some(on_phone) = self.listing(dev)? else {
            return Ok(SizeCheck::default());
        };
        let doubtful: Vec<(&str, u64)> = self
            .files
            .iter()
            .filter(|(key, f)| on_phone.get(*key).map(|(size, _)| *size) != Some(f.size))
            .map(|(_, f)| (f.path.as_str(), f.size))
            .collect();
        check_sizes(dev, STORAGE_ROOT, false, &doubtful)
    }
}
