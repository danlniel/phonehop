//! What one job sent to one folder of shared storage, over all its tries: what a later try
//! need not send again, and whether everything arrived.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use super::resume::resume;
use super::{PhoneFiles, find_files};
use crate::Result;
use crate::category::phone_tar::{SizeCheck, check_sizes};
use crate::device::{Device, STORAGE_ROOT};
use crate::journal::{LoggedFile, LoggedStream};
use crate::model::category::item_folder;

struct SentFile {
    path: String,
    /// Its path where it comes from: another one when the phone refuses that (see `new_path`).
    from: String,
    size: u64,
    mtime: u64,
    /// The phone's file it was to replace.
    was: Option<(u64, u64)>,
}

/// A file that the phone got something else for (see `SentFiles::got_wrong`).
pub(super) struct Wrong {
    pub path: String,
    /// Its path where it comes from.
    pub from: String,
    pub size: u64,
}

#[derive(Default)]
pub struct SentFiles {
    /// What the phone had right before the first file was sent.
    pub(super) before: Rc<PhoneFiles>,
    /// By `storage_key`.
    files: BTreeMap<String, SentFile>,
    /// The folder before this try, size and time by `storage_key`; empty in the first try.
    on_phone: HashMap<String, (u64, u64)>,
    /// Files that may be cut short on the phone.
    cut_short: BTreeSet<String>,
    writing: Option<String>,
    /// The keys this try sent, in that order.
    stream: Vec<String>,
    /// The phone's clock when the last try began, and when data last moved in it.
    from: Option<u64>,
    until: Option<u64>,
    /// Files this job wrote whole that changed on the phone since, or have a larger file in
    /// their place: the phone's own now, like any other.
    changed: HashSet<String>,
    /// `on_phone` is a listing of this job, not empty for want of one.
    listed: bool,
    /// Files a look found cut short by an earlier try: this job's to finish, by key.
    unfinished: HashSet<String>,
    /// Paths where the phone got something else than the file: the old phone of a transfer
    /// sent its header and could not open it (Android 9 and 10). Deleted on the phone before
    /// anything else.
    not_theirs: BTreeSet<String>,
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
        let folder = item_folder(&any.path);
        Ok(Some(find_files(dev, folder)?.unwrap_or_default()))
    }

    /// Before each try: what did the earlier ones leave on the phone? Only the file the
    /// phone's tar was writing when a try broke is ours to finish (see `resume`).
    pub(super) fn look_again(&mut self, dev: &dyn Device) -> Result<()> {
        let Some(on_phone) = self.listing(dev)? else {
            return Ok(());
        };
        let last_try = LoggedStream {
            folder: None,
            files: self
                .stream
                .iter()
                .filter_map(|key| self.files.get(key))
                .map(|f| LoggedFile {
                    path: f.path.clone(),
                    size: Some(f.size),
                    mtime: Some(f.mtime),
                    was: f.was,
                })
                .collect(),
            from: self.from,
            until: self.until,
            whole: false,
        };
        let r = resume(&[last_try], &on_phone, dev.info().sdk);
        let in_last_try: HashSet<&String> = self.stream.iter().collect();
        let mut unfinished: HashSet<String> = HashSet::new();
        let mut not_ours: Vec<String> = Vec::new();
        for (key, f) in &self.files {
            let Some(&there) = on_phone.get(key) else {
                continue; // it did not arrive: sent again
            };
            if there == (f.size, f.mtime) {
                continue; // whole
            }
            // No write of ours leaves more than was sent: a larger file is somebody else's.
            let theirs = there.0 > f.size;
            // The last try sent it, but it never got there: it is what it was before.
            let untouched = in_last_try.contains(key) && f.was == Some(there);
            // Cut short before, and as it was at the last look: nobody touched it since.
            let still_cut = self.unfinished.contains(key)
                && !r.reached.contains(key)
                && self.on_phone.get(key) == Some(&there);
            if !theirs && (r.cut_short.contains(key) || still_cut) {
                unfinished.insert(key.clone());
            } else if theirs || !untouched {
                not_ours.push(key.clone());
            }
        }
        self.unfinished = unfinished;
        for key in not_ours {
            self.files.remove(&key);
            self.changed.insert(key);
        }
        self.on_phone = on_phone;
        self.listed = true;
        self.writing = None;
        self.stream.clear();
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

    /// This job wrote the file, and the phone has another version now: that one counts, not
    /// the one from before the job.
    pub(super) fn changed_on_phone(&self, key: &str) -> bool {
        self.changed.contains(key)
    }

    /// What the phone has at this place since this job last looked; None when it did not
    /// look yet (then the listing from before the job counts).
    pub(super) fn was(&self, key: &str) -> Option<Option<(u64, u64)>> {
        self.listed.then(|| self.on_phone.get(key).copied())
    }

    /// This file is sent next; the one before it was sent whole.
    pub(super) fn write(
        &mut self,
        key: String,
        path: &str,
        from: &str,
        size: u64,
        mtime: u64,
        was: Option<(u64, u64)>,
    ) {
        self.written();
        self.cut_short.insert(path.to_string());
        self.writing = Some(path.to_string());
        self.stream.push(key.clone());
        let path = path.to_string();
        let file = SentFile {
            path,
            from: from.to_string(),
            size,
            mtime,
            was,
        };
        self.files.insert(key, file);
    }

    pub(super) fn written(&mut self) {
        if let Some(path) = self.writing.take() {
            self.cut_short.remove(&path);
        }
    }

    /// A try begins when the phone's clock says this.
    pub(super) fn started(&mut self, phone_secs: Option<u64>) {
        self.from = phone_secs;
    }

    /// The try ended when the phone's clock said this.
    pub(super) fn ended(&mut self, phone_secs: Option<u64>) {
        self.until = phone_secs;
    }

    /// Of the files this job sent, in any try, those that `wrong` says the phone got something
    /// else for, by their path where they come from. They are not this job's any more, and wait
    /// to be deleted on the phone.
    pub(super) fn got_wrong(&mut self, wrong: impl Fn(&str) -> bool) -> Vec<Wrong> {
        let sent = self.files.iter().filter(|(_, f)| wrong(&f.from));
        let keys: Vec<String> = sent.map(|(key, _)| key.clone()).collect();
        let mut wrong = Vec::new();
        for key in keys {
            let Some(f) = self.files.remove(&key) else {
                continue;
            };
            self.stream.retain(|k| *k != key);
            self.cut_short.remove(&f.path);
            if self.writing.as_ref() == Some(&f.path) {
                self.writing = None;
            }
            self.not_theirs.insert(f.path.clone());
            wrong.push(Wrong {
                path: f.path,
                from: f.from,
                size: f.size,
            });
        }
        wrong
    }

    /// What the phone has in place of files it got something else for (see `got_wrong`).
    pub(super) fn to_delete(&self) -> &BTreeSet<String> {
        &self.not_theirs
    }

    /// They are gone from the phone.
    pub(super) fn deleted(&mut self) {
        self.not_theirs.clear();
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
