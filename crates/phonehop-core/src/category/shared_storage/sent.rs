//! What one job sent to one folder of shared storage, over all its tries: what a later try
//! need not send again, and whether everything arrived.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::find_files;
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};
use crate::{Error, Result};

/// Prints how many bytes each file really has, or `missing`. `wc` alone would only repeat
/// the size that the listing showed.
pub const READ_SIZES_SCRIPT: &str =
    "for f; do if [ -f \"$f\" ]; then cat \"$f\" | wc -c; else echo missing; fi; done";

/// Paths per `READ_SIZES_SCRIPT`: they all have to fit in one command.
const FILES_PER_COMMAND: usize = 20;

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

    /// A file that appeared since the job began, and that this job did not send.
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

    /// The files that do not have their size on the phone, each with what is there. A file is
    /// read before it is called broken: a listing can be old, and cannot show every name.
    pub fn broken(&self, dev: &dyn Device) -> Result<Vec<String>> {
        let Some(on_phone) = self.listing(dev)? else {
            return Ok(Vec::new());
        };
        let doubtful: Vec<&SentFile> = self
            .files
            .iter()
            .filter(|(key, f)| on_phone.get(*key).map(|(size, _)| *size) != Some(f.size))
            .map(|(_, f)| f)
            .collect();
        let mut broken = Vec::new();
        for files in doubtful.chunks(FILES_PER_COMMAND) {
            let paths = files.iter().map(|f| format!("{STORAGE_ROOT}/{}", f.path));
            let cmd = Cmd::new("sh")
                .args(["-c", READ_SIZES_SCRIPT, "sh"])
                .args(paths);
            let answer = dev.run(&cmd)?.text();
            let mut sizes = answer.lines().map(str::trim);
            for f in files {
                // One line for each file, unless the phone was lost.
                let there = sizes
                    .next()
                    .ok_or_else(|| Error::DeviceGone(dev.info().serial.clone()))?;
                match there.parse::<u64>() {
                    Ok(size) if size == f.size => {}
                    Ok(size) => broken.push(format!("{} ({size} of {} bytes)", f.path, f.size)),
                    Err(_) => broken.push(format!("{} ({there})", f.path)),
                }
            }
        }
        Ok(broken)
    }
}
