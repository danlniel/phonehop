//! Sends photos and files from the backup to the phone.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use crate::category::phone_tar::{
    self, AfterBreak, BrokenFile, Copied, EntryError, Sender, Target,
};
use crate::category::shared_storage::exclude::{PhoneSkips, is_excluded};
use crate::category::shared_storage::iphone::Photo;
use crate::category::shared_storage::names::{changes, new_path};
use crate::category::shared_storage::sent::Wrong;
use crate::category::shared_storage::{PhoneFiles, SentFiles, list_paths, list_target};
use crate::counting_reader::CountingReader;
use crate::device::clock::PhoneClock;
use crate::device::cmd::Cmd;
use crate::device::framework::{MEDIA_TIMEOUT, takes_files};
use crate::device::quote::sh_quote;
use crate::device::{Device, STORAGE_ROOT};
use crate::error::one_line;
use crate::format::SeriesKind;
use crate::format::part_reader::SeriesReader;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::iphone::{CAMERA_ROLL, IphoneBackup};
use crate::model::category::{classify, may_be_android};
use crate::model::source::Source;
use crate::stop::StopFlag;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    KeepPhone,
    Overwrite,
}

/// How a restore treats the phone: what it already has, and what to do about it.
#[derive(Debug, Clone, Copy)]
pub struct RestoreRules<'a> {
    /// What the phone had before the job. Its folders, and its files where the backup has a
    /// folder, always stay.
    pub on_phone: &'a PhoneFiles,
    /// What to do with a file that differs.
    pub conflict: Conflict,
    /// Bytes the files may take on the phone, each rounded up to 4 KiB. Before a file would
    /// go past it, the stream ends at that file's boundary and nothing more is sent.
    pub space_left: u64,
    /// Files (by `storage_key`) an interrupted earlier restore of this backup was writing:
    /// they are phonehop's own, so a different version on the phone is replaced, not kept.
    pub cut_short: &'a HashSet<String>,
    /// What other folders of the backup put into the same folder of this phone.
    pub taken: &'a Taken,
    /// The user's word to stop: no file starts after it.
    pub stop: &'a StopFlag,
}

/// Names that the other series of a job put into one folder of the phone: an older
/// phone told `Ä` and `ä` apart, a newer one does not. The path in the backup and whether it is
/// a folder, by `storage_key` of its place on the phone.
#[derive(Debug, Default)]
pub struct Taken(HashMap<String, (String, bool)>);

impl Taken {
    /// What a series put there; the first name counts.
    pub fn add(&mut self, accepted: &[(String, String, bool)]) {
        for (key, path, is_folder) in accepted {
            let folders = key.match_indices('/').zip(path.match_indices('/'));
            for ((k, _), (p, _)) in folders {
                let folder = (path[..p].to_string(), true);
                self.0.entry(key[..k].to_string()).or_insert(folder);
            }
            let entry = (path.clone(), *is_folder);
            self.0.entry(key.clone()).or_insert(entry);
        }
    }

    /// Why this entry cannot go where another series put a name already. `from`: its path in the
    /// backup.
    fn refuses(&self, sender: &Sender, key: &str, from: &str, is_folder: bool) -> Option<String> {
        let above = key.match_indices('/').map(|(i, _)| &key[..i]);
        if let Some((other, _)) = above.filter_map(|k| self.0.get(k)).find(|(_, f)| !f) {
            return Some(format!("{} has {other} as a file", sender.source().the()));
        }
        match self.0.get(key) {
            Some((_, true)) if is_folder => None,
            Some((other, _)) => Some(sender.same_name(from, other)),
            None => None,
        }
    }
}

const BLOCK: u64 = 4096;

/// How often the log notes the phone's time while data flows.
const NOTE_TIME_EVERY: Duration = Duration::from_secs(10);

/// Notes the phone's time in the log with the first file of a stream, then every few seconds:
/// a run that is killed has no end to note it at. A time that cannot be noted only makes the
/// next run go by the order of the files alone.
fn note_time(log: &mut dyn SendLog, clock: &PhoneClock, noted: &mut Option<Instant>) {
    if noted.is_none_or(|t| t.elapsed() >= NOTE_TIME_EVERY) {
        *noted = Some(Instant::now());
        let _ = clock.now().map(|t| log.until(t));
    }
}

/// Where a restore notes what it sends, so that a later run knows which file may be cut
/// short (see `resume`).
pub trait SendLog {
    /// A new stream into this folder begins, at this time of the phone's clock.
    fn stream(&mut self, folder: &str, from: Option<u64>) -> Result<()>;
    /// This file goes into the stream next, with its size and date in the backup; `was`: the
    /// phone's file it is to replace.
    fn file(&mut self, path: &str, size: u64, mtime: u64, was: Option<(u64, u64)>) -> Result<()>;
    /// The phone still took data at this time of its clock.
    fn until(&mut self, phone_secs: u64) -> Result<()>;
    /// Every file of the stream arrived whole.
    fn whole(&mut self) -> Result<()>;
    /// What the phone has at `path` is not what the stream sent for it (the old phone of a
    /// transfer could not open that file): the next run replaces it, even with the same size
    /// and date. The stream goes on.
    fn not_theirs(&mut self, path: &str, phone_secs: Option<u64>) -> Result<()>;
}

/// No log: nobody finishes these streams later.
impl SendLog for () {
    fn stream(&mut self, _: &str, _: Option<u64>) -> Result<()> {
        Ok(())
    }
    fn whole(&mut self) -> Result<()> {
        Ok(())
    }
    fn file(&mut self, _: &str, _: u64, _: u64, _: Option<(u64, u64)>) -> Result<()> {
        Ok(())
    }
    fn until(&mut self, _: u64) -> Result<()> {
        Ok(())
    }
    fn not_theirs(&mut self, _: &str, _: Option<u64>) -> Result<()> {
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreStats {
    pub files: u64,
    pub bytes: u64,
    pub identical: u64,
    pub conflicts: u64,
    pub restored: Vec<String>,
    pub warnings: Vec<String>,
    /// Files and folders that have another name on the phone, because it refuses theirs.
    pub renamed: Vec<Renamed>,
    /// Space the sent files take, counted against `space_left`.
    pub space_used: u64,
    /// `space_left` ran out: `not_restored` files were not sent.
    pub full: bool,
    pub not_restored: u64,
    /// Files that are not whole on the phone after the end.
    pub broken: Vec<BrokenFile>,
    /// Every entry this try took: the key of its place on the phone, its path in the backup, and
    /// whether it is a folder (see `Taken`).
    pub accepted: Vec<(String, String, bool)>,
    /// In a transfer: files of the old phone that the exclude rules left out.
    pub excluded: u64,
    /// Photos that the backup of an iPhone lists but does not hold whole. The others came.
    pub unread: Vec<String>,
    /// The user stopped it: no file started after that.
    pub stopped: bool,
}

/// A file or folder that has another name on the phone (see `new_path`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    pub from: String,
    pub to: String,
    /// The phone has another version, or a folder, under the old name: it got that before it was
    /// updated.
    keeps_old: bool,
}

impl Renamed {
    fn warning(&self) -> String {
        let Renamed { from, to, .. } = self;
        let stays = match self.keeps_old {
            true => format!(". The phone's own {from} stays, too"),
            false => String::new(),
        };
        format!("{from} is now {to}: Android 11 and later refuse its old name{stays}")
    }
}

/// The folder a series restores into: one plain name, never one that is `Android` on some
/// phone, or the folder of one app in `Android/media`.
fn series_folder(series: &str) -> Result<String> {
    let kind = SeriesKind::parse(series);
    let safe = match &kind {
        SeriesKind::Media { top } => {
            !top.contains(['/', '\0']) && classify(top).is_some() && !may_be_android(top)
        }
        // `parse` takes one plain name only.
        SeriesKind::AppMedia { .. } => true,
        _ => false,
    };
    kind.folder()
        .filter(|_| safe)
        .ok_or_else(|| Error::UnsafePath(series.to_string()))
}

/// Files of the phone where the backup has a folder, each with the number of files in that
/// folder that were not restored.
#[derive(Default, Debug)]
struct BlockedFolders(BTreeMap<String, u64>);

impl BlockedFolders {
    /// Is a file of the phone at the place of this entry's folder, or above it? Then the
    /// entry is not sent: from Android 11 on, tar would delete that file.
    fn block(&mut self, on_phone: &PhoneFiles, key: &str, rel: &str, is_file: bool) -> bool {
        let ends = key.match_indices('/').map(|(i, _)| i);
        let ends = ends.chain((!is_file).then_some(key.len()));
        let Some(names) = ends
            .enumerate()
            .find(|(_, end)| on_phone.files.contains_key(&key[..*end]))
            .map(|(n, _)| n + 1)
        else {
            return false;
        };
        let folder: Vec<&str> = rel.split('/').take(names).collect();
        *self.0.entry(folder.join("/")).or_default() += u64::from(is_file);
        true
    }

    fn warnings(self, source: Source) -> impl Iterator<Item = String> {
        let (from, done) = (source.the(), source.done());
        self.0.into_iter().map(move |(folder, files)| {
            let lost = match files {
                0 => String::new(),
                1 => format!("; 1 file in it was not {done}"),
                n => format!("; {n} files in it were not {done}"),
            };
            format!("kept the phone's own file {folder}: {from} has a folder there{lost}")
        })
    }
}

/// Where the entries of one folder come from.
pub enum Entries<'a> {
    /// The parts of a backup's series.
    Backup(SeriesReader<'a>),
    /// In a transfer, the same folder of the old phone, read while it is sent.
    Phone(PhoneFolder<'a>),
    /// Photos of an iPhone backup, read while they are sent.
    Iphone(IphoneFolder<'a>),
}

/// The photos of an iPhone backup that go to one folder of the phone.
pub struct IphoneFolder<'a> {
    pub backup: &'a IphoneBackup,
    /// All that the backup gives (`iphone::list`).
    pub photos: &'a [Photo],
    /// `DCIM` or `Pictures`.
    pub folder: String,
}

impl IphoneFolder<'_> {
    pub fn files(&self) -> impl Iterator<Item = &Photo> {
        let is_in = |to: &str| {
            let below = to.strip_prefix(self.folder.as_str());
            below.is_some_and(|rest| rest.starts_with('/'))
        };
        self.photos.iter().filter(move |p| is_in(&p.to))
    }
}

/// A folder of the old phone in a transfer.
pub struct PhoneFolder<'a> {
    pub source: &'a dyn Device,
    /// Its path below the storage: `DCIM`, or `Android/media/<app>`.
    pub folder: String,
    /// The user's exclude rules.
    pub excludes: &'a [String],
    /// What the old phone's own tar can leave out (`plan_excludes`).
    pub skips: &'a PhoneSkips,
}

impl Entries<'_> {
    /// Where they come from.
    fn source(&self) -> Source {
        match self {
            Entries::Backup(series) => series.source(),
            Entries::Phone(_) => Source::OldPhone,
            Entries::Iphone(_) => Source::Backup,
        }
    }

    /// The folder of the phone that they go to; None for a series without parts.
    fn folder(&self) -> Result<Option<String>> {
        let of = |folder: &str| series_folder(&SeriesKind::of_folder(folder).series()).map(Some);
        match self {
            Entries::Backup(series) => series
                .parts()
                .first()
                .map(|part| series_folder(&part.series))
                .transpose(),
            Entries::Phone(from) => of(&from.folder),
            Entries::Iphone(from) => of(&from.folder),
        }
    }
}

/// How much of a file name list goes on one command line, quoted: Android takes more, but a
/// phone with a long environment may not, and Windows takes 32,767 characters for adb and all
/// it is given.
const MAX_NAMES_BYTES: usize = 24_000;

/// `tar -c` of the old phone's storage, to stdout.
fn tar_c() -> Cmd {
    Cmd::new("tar").args(["-c", "-f", "-", "-C", STORAGE_ROOT])
}

/// What one read of the old phone leaves to do.
enum ReadEnd {
    /// Nothing: it ended, or the user stopped it.
    Done,
    /// Android 9 and 10: tar could not open the files in `unopened`, so what came after them
    /// was lost. What it did not send (`seen` has what it did) is read again without them;
    /// `error` when that cannot help.
    Again {
        seen: HashSet<String>,
        unopened: HashSet<String>,
        error: Error,
    },
}

/// The end of a warning about a file that did not move.
const KEEPS_ITS_OWN: &str = ", and the new phone keeps its own version";

/// Why tar did not send a file.
enum NotRead {
    Unopened,
    /// Gone from the phone since it was listed.
    Gone,
    Unread,
}

/// What tar says it could not read, each as `rel` and why; None when it says anything else,
/// or names something that is no safe path.
fn complaints(stderr: &str) -> Option<Vec<(String, NotRead)>> {
    let mut found = Vec::new();
    for line in stderr.lines().filter(|l| !l.trim().is_empty()) {
        let said = line.strip_prefix("tar: ")?;
        let (name, why) = match said.strip_prefix("can't open '") {
            Some(rest) => (rest.rsplit_once("': ")?.0, NotRead::Unopened),
            None => {
                let said = said.strip_prefix("No ").unwrap_or(said); // Android 9
                let (name, why) = said.rsplit_once(": ")?;
                match why {
                    "No such file or directory" => (name, NotRead::Gone),
                    _ => (name, NotRead::Unread),
                }
            }
        };
        let name = name.strip_prefix("./")?;
        found.push((safe_rel_path(name).ok()?, why));
    }
    Some(found)
}

/// Deletes what the phone has in place of files it got something else for (see
/// `SentFiles::got_wrong`). Only when its `tar -x` is done.
fn delete_not_theirs(dev: &dyn Device, sent: &mut SentFiles) -> Result<()> {
    if sent.to_delete().is_empty() {
        return Ok(());
    }
    let paths = sent
        .to_delete()
        .iter()
        .map(|p| format!("{STORAGE_ROOT}/{p}"));
    let cmd = Cmd::new("rm").arg("-f").args(paths).end_marked();
    let out = dev.run(&cmd)?;
    match out.end_mark() {
        Some((_, 0)) => {}
        Some((_, code)) => {
            return Err(Error::Command {
                cmd: cmd.render(),
                code,
                stderr: out.stderr,
            });
        }
        // adb before 35.0.1 lost the phone and did not say so.
        None => return Err(Error::DeviceGone(dev.info().serial.clone())),
    }
    sent.deleted();
    Ok(())
}

/// One stream into the phone's `tar -x`: what each entry is checked against, and what it
/// tells.
struct Stream<'a, 'd> {
    sender: &'a mut Sender<'d>,
    rules: &'a RestoreRules<'a>,
    sent: &'a mut SentFiles,
    stats: &'a mut RestoreStats,
    progress: &'a mut dyn FnMut(u64),
    log: &'a mut dyn SendLog,
    clock: &'a PhoneClock,
    moved: &'a mut SystemTime,
    blocked: BlockedFolders,
    time_noted: Option<Instant>,
    /// The folders this stream took, by `storage_key`.
    folders: HashSet<String>,
    /// The phone's Android version.
    sdk: u32,
    /// The new paths in `stats.renamed`.
    renamed: HashSet<String>,
}

/// Where the phone gets a file or folder.
enum Place {
    /// At its own path.
    Own,
    /// Nowhere: the phone has this folder, and would not take its name again.
    There,
    /// The phone refuses its name: at this one.
    New(String),
}

impl Stream<'_, '_> {
    /// One entry of a backup's part, for the folder `top`.
    fn entry<R: Read>(&mut self, e: &mut tar::Entry<'_, R>, top: &str) -> Result<()> {
        let rel = safe_rel_path(&e.path()?.to_string_lossy())?;
        // Only `on_phone` (the series' own folder) guards against overwriting, and of
        // Android/ only the series' own media folder is restored: an entry anywhere else
        // is refused.
        if rel != top && !rel.starts_with(&format!("{top}/")) {
            return Err(Error::UnsafePath(rel));
        }
        let mtime = e.header().mtime().unwrap_or(0);
        let mode = e.header().mode().unwrap_or(0o660);
        // Shared storage holds only folders and files. tar -x would first remove what the
        // phone has at a link's path, so links and special entries are never sent.
        let kind = match e.header().entry_type() {
            tar::EntryType::Directory => EntryKind::Dir,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                EntryKind::File { size: e.size() }
            }
            other => {
                let done = self.sender.source().done();
                self.stats
                    .warnings
                    .push(format!("skipped {rel}: {other:?} entries are not {done}"));
                return Ok(());
            }
        };
        self.send(rel, mtime, mode, kind, e)
    }

    /// Sends one folder or file, or leaves it out and says why in `stats`.
    fn send(
        &mut self,
        rel: String,
        mtime: u64,
        mode: u32,
        kind: EntryKind,
        data: &mut dyn Read,
    ) -> Result<()> {
        let is_file = kind != EntryKind::Dir;
        let from = rel;
        let rel = match self.new_place(&from, kind.file_size().map(|size| (size, mtime))) {
            Place::Own => from.clone(),
            Place::There => return Ok(()),
            // Its folder may not be there yet: tar makes it.
            Place::New(rel) => rel,
        };
        let (rules, stats) = (self.rules, &mut *self.stats);
        let key = self.sender.key(&rel);
        // First: what another series of this job put there is not the phone's own.
        let source = self.sender.source();
        let refused = rules.taken.refuses(self.sender, &key, &from, !is_file);
        if refused.is_none() && self.blocked.block(rules.on_phone, &key, &rel, is_file) {
            stats.conflicts += u64::from(is_file);
            return Ok(());
        }
        if let Some(why) = refused.or_else(|| self.sender.accept_as(&rel, &from, &kind)) {
            stats.warnings.push(format!("skipped {from}: {why}"));
            return Ok(());
        }
        if is_file && (stats.stopped || rules.stop.is_set()) {
            stats.stopped = true;
            return Ok(());
        }
        if !is_file {
            self.folders.insert(key.clone());
        }
        stats.accepted.push((key.clone(), from.clone(), !is_file));
        if let EntryKind::File { size } = kind {
            if rules.on_phone.folders.contains(&key) {
                stats.conflicts += 1;
                stats.warnings.push(format!(
                    "kept the phone's own folder {rel}: {} has a file there, which was not {}",
                    source.the(),
                    source.done()
                ));
                return Ok(());
            }
            // What the phone had before the job, unless this job wrote the file and the
            // phone has another version since.
            let changed = self.sent.changed_on_phone(&key);
            let before = (!changed).then(|| rules.on_phone.files.get(&key).copied());
            if let Some((have_size, have_mtime)) =
                before.flatten().or_else(|| self.sent.new_on_phone(&key))
            {
                // A file an earlier run left not whole may have the size and date, too (see
                // `SendLog::not_theirs`).
                if have_size == size && have_mtime == mtime && !rules.cut_short.contains(&key) {
                    stats.identical += 1;
                    self.note_new_name(&from, &rel);
                    return Ok(());
                }
                // An earlier restore left at most what the backup has.
                let ours = !changed && rules.cut_short.contains(&key) && have_size <= size;
                if rules.conflict == Conflict::KeepPhone && !ours {
                    stats.conflicts += 1;
                    // A file an interrupted restore cut short looks like this, too.
                    stats.warnings.push(format!(
                        "kept the phone's own {rel} ({have_size} bytes; {} is {size} bytes)",
                        source.its()
                    ));
                    self.note_new_name(&from, &rel);
                    return Ok(());
                }
            }
            let cost = size.div_ceil(BLOCK) * BLOCK;
            let whole = self.sent.is_whole(&key, size, mtime);
            if !whole && (stats.full || stats.space_used + cost > rules.space_left) {
                stats.full = true;
                stats.not_restored += 1;
                return Ok(());
            }
            stats.space_used += cost;
            stats.files += 1;
            stats.bytes += size;
            stats.restored.push(rel.clone());
            self.note_new_name(&from, &rel);
            if whole {
                (self.progress)(size);
                return Ok(());
            }
            // What the phone has in its place now: a later run must tell it from what
            // tar left.
            let was = self
                .sent
                .was(&key)
                .unwrap_or_else(|| rules.on_phone.files.get(&key).copied());
            self.log.file(&rel, size, mtime, was)?;
            note_time(self.log, self.clock, &mut self.time_noted);
            self.sent.write(key, &rel, &from, size, mtime, was);
        }
        if self.stats.full {
            return Ok(()); // no folders either once the phone is full
        }
        self.note_new_name(&from, &rel);
        let meta = EntryMeta {
            path: rel,
            mtime,
            mode,
            kind,
        };
        let (moved, progress, log) = (&mut *self.moved, &mut *self.progress, &mut *self.log);
        let (clock, time_noted) = (self.clock, &mut self.time_noted);
        let mut counted = CountingReader {
            inner: data,
            progress: &mut |n| {
                *moved = SystemTime::now();
                progress(n);
                note_time(log, clock, time_noted);
            },
        };
        self.sender.send(&meta, &mut counted)
    }

    /// Where the phone gets this file or folder: `file` is a file's size and time.
    fn new_place(&self, rel: &str, file: Option<(u64, u64)>) -> Place {
        let Some(new) = new_path(rel, self.sdk) else {
            return Place::Own;
        };
        let key = self.sender.key(rel);
        let on_phone = self.rules.on_phone;
        let Some(file) = file else {
            return match on_phone.folders.contains(&key) {
                true => Place::There,
                false => Place::New(new),
            };
        };
        if on_phone.files.get(&self.sender.key(&new)) == Some(&file) {
            return Place::New(new);
        }
        // A phone that was updated to Android 11 or later still has it under its old name. To
        // replace it there, tar would delete it, and then not be allowed to make the new one.
        let stays = on_phone.files.get(&key).is_some_and(|have| {
            let keeps = self.rules.conflict == Conflict::KeepPhone;
            (keeps || *have == file) && !self.rules.cut_short.contains(&key)
        });
        match stays {
            true => Place::Own,
            false => Place::New(new),
        }
    }

    /// The key of the place where the phone gets this file (see `new_place`).
    fn key_of_place(&self, rel: &str, file: Option<(u64, u64)>) -> String {
        match self.new_place(rel, file) {
            Place::New(new) => self.sender.key(&new),
            Place::Own | Place::There => self.sender.key(rel),
        }
    }

    /// Notes each name in the path `from` that is another one in `to`, on the phone. A folder
    /// counts once, whatever is in it.
    fn note_new_name(&mut self, from: &str, to: &str) {
        for (from, to) in changes(from, to) {
            if self.renamed.insert(to.to_string()) {
                let old = self.sender.key(from);
                let on_phone = self.rules.on_phone;
                self.stats.renamed.push(Renamed {
                    from: from.to_string(),
                    to: to.to_string(),
                    keeps_old: on_phone.files.contains_key(&old) || on_phone.folders.contains(&old),
                });
            }
        }
    }

    /// The parts of a backup's series, entry by entry.
    fn backup(&mut self, series: SeriesReader) -> Result<()> {
        for part in series.parts() {
            let top = series_folder(&part.series)?;
            let mut ar = series.open(part)?;
            for entry in ar.entries()? {
                self.entry(&mut entry?, &top)?;
                if self.stats.stopped {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The photos of an iPhone backup. One that cannot be read does not keep back the others.
    fn iphone(&mut self, from: &IphoneFolder) -> Result<()> {
        for photo in from.files() {
            let rel = safe_rel_path(&photo.to)?;
            let (size, mut file): (u64, Box<dyn Read>) = match &photo.from {
                None => (0, Box::new(io::empty())),
                Some(path) => match from.backup.open_file(CAMERA_ROLL, path) {
                    Ok(file) => (file.len(), Box::new(file)),
                    Err(_) => {
                        self.stats.unread.push(rel);
                        continue;
                    }
                },
            };
            self.make_folders_above(&rel)?;
            let kind = EntryKind::File { size };
            self.send(rel, photo.taken, 0o660, kind, &mut file)?;
            if self.stats.stopped {
                return Ok(());
            }
        }
        Ok(())
    }

    /// A folder of the old phone. Only the files the new phone lacks, or has in another
    /// version that it does not keep, are read: in one stream of the whole folder when the new
    /// phone has none of it and nothing is left out, otherwise named in batches.
    fn phone(&mut self, from: &PhoneFolder, top: &str) -> Result<()> {
        let mut wanted = Vec::new();
        // The listing has these names changed: tar cannot be given them.
        let mut not_text = Vec::new();
        // Those that take the place of a file of the new phone's own. On Android 9 and 10 that
        // file is gone before tar says that it cannot open the other, so it is asked first.
        let mut replaces = HashSet::new();
        let asks_first = self.rules.conflict == Conflict::Overwrite
            && phone_tar::sends_a_header_first(from.source);
        let mut leaves_out = false;
        for (rel, size, mtime) in list_paths(from.source, &from.folder)? {
            let Ok(rel) = safe_rel_path(&rel) else {
                self.stats
                    .warnings
                    .push(format!("skipped unsafe path from the old phone: {rel}"));
                continue;
            };
            if is_excluded(&rel, from.excludes) {
                self.stats.excluded += 1;
                leaves_out = true;
                continue;
            }
            let key = self.key_of_place(&rel, Some((size, mtime)));
            let changed = self.sent.changed_on_phone(&key);
            let before = (!changed).then(|| self.rules.on_phone.files.get(&key).copied());
            let have = before.flatten().or_else(|| self.sent.new_on_phone(&key));
            // What an earlier run left not whole may have the size and date, too.
            let is_there = have == Some((size, mtime)) && !self.rules.cut_short.contains(&key);
            // What an earlier run left there is not the phone's own (see `send`).
            let is_own = |(have_size, _)| {
                changed || !self.rules.cut_short.contains(&key) || have_size > size
            };
            // The new phone has it, or keeps its own version: `send` says so, as when the file
            // comes in the stream, and no other file gets its place. It is not read. A name that
            // is no text is shown with a `�`, so it may only look like the new phone's: it is
            // left out below, as before.
            let is_text = !rel.contains(char::REPLACEMENT_CHARACTER);
            let keeps = self.rules.conflict == Conflict::KeepPhone && is_text;
            if is_there || keeps && have.is_some_and(is_own) {
                leaves_out = true;
                let (kind, sent_before) = (EntryKind::File { size }, self.stats.files);
                self.send(rel, mtime, 0o660, kind, &mut io::empty())?;
                debug_assert_eq!(self.stats.files, sent_before, "a kept file was sent");
                continue;
            }
            if asks_first && have.is_some_and(is_own) {
                replaces.insert(rel.clone());
            }
            match rel.contains(char::REPLACEMENT_CHARACTER) {
                true => not_text.push(rel),
                false => wanted.push(rel),
            }
        }
        if wanted.is_empty() && not_text.is_empty() {
            return Ok(());
        }
        let new = new_path(top, self.sdk);
        let tops = new.as_deref().into_iter().chain([top]);
        let inside: Vec<String> = tops.map(|t| format!("{}/", self.sender.key(t))).collect();
        let files = self.rules.on_phone.files.keys();
        let mut there = files.filter(|k| inside.iter().any(|top| k.starts_with(top)));
        let new_has_some = there.next().is_some();
        if !leaves_out && !new_has_some && self.sent.is_empty() {
            let patterns = from.skips.patterns.iter();
            let cmd = tar_c()
                .args(patterns.flat_map(|p| ["--exclude", p.as_str()]))
                .arg(format!("./{}", from.folder));
            // It sends the names that are no text, too, and says so.
            let ReadEnd::Again { seen, unopened, .. } = self.read(from, &cmd, top, false)? else {
                return Ok(());
            };
            // The rest, named: one stream would send the whole folder again.
            let left = |rel: &String| !seen.contains(rel) && !unopened.contains(rel);
            wanted.retain(left);
            not_text.retain(left);
        }
        for rel in not_text {
            let warning = format!("skipped {rel}: its name is not valid text");
            self.stats.warnings.push(warning);
        }
        let mut batch: Vec<String> = Vec::new();
        let mut bytes = 0;
        for rel in wanted {
            // As it goes on the command line: quoted, and a space.
            let cost = sh_quote(&format!("./{rel}")).len() + 1;
            if !batch.is_empty() && bytes + cost > MAX_NAMES_BYTES {
                self.read_named(from, std::mem::take(&mut batch), &replaces, top)?;
                if self.stats.stopped {
                    return Ok(());
                }
                bytes = 0;
            }
            bytes += cost;
            batch.push(rel);
        }
        self.read_named(from, batch, &replaces, top)
    }

    /// Reads these files of the old phone; again without those that it could not open, as
    /// long as that leaves fewer to read. Of those in `replaces` only what it can open.
    fn read_named(
        &mut self,
        from: &PhoneFolder,
        mut rels: Vec<String>,
        replaces: &HashSet<String>,
        top: &str,
    ) -> Result<()> {
        let ask = rels.iter().filter(|rel| replaces.contains(*rel));
        let ask: Vec<String> = ask.map(|rel| format!("./{rel}")).collect();
        if !ask.is_empty() {
            for name in phone_tar::cannot_open(from.source, STORAGE_ROOT, &ask)? {
                let rel = name.trim_start_matches("./");
                rels.retain(|r| r != rel);
                self.kept_out(rel, &format!("could not open {rel}"));
            }
        }
        while !rels.is_empty() {
            let cmd = tar_c().args(rels.iter().map(|rel| format!("./{rel}")));
            let ReadEnd::Again {
                seen,
                unopened,
                error,
            } = self.read(from, &cmd, top, true)?
            else {
                return Ok(());
            };
            let before = rels.len();
            rels.retain(|rel| !seen.contains(rel) && !unopened.contains(rel));
            if rels.len() == before {
                return Err(error);
            }
        }
        Ok(())
    }

    /// Reads one `tar -c` of the old phone into the stream. `named`: only files were named,
    /// so their folders are made first.
    fn read(&mut self, from: &PhoneFolder, cmd: &Cmd, top: &str, named: bool) -> Result<ReadEnd> {
        let source = from.source;
        // Every entry that came, folders too, as `rel`.
        let mut seen: HashSet<String> = HashSet::new();
        // The entry that came last, if it has data.
        let mut last: Option<String> = None;
        let copied = phone_tar::read_entries(source, cmd, AfterBreak::GiveUp, |e| {
            last = None;
            let path = e.path_bytes();
            let Ok(raw) = std::str::from_utf8(&path) else {
                let shown = String::from_utf8_lossy(&path);
                let shown = shown.strip_prefix("./").unwrap_or(&shown);
                let warning = format!("skipped {shown}: its name is not valid text");
                seen.insert(shown.to_string());
                last = (e.size() > 0).then(|| shown.to_string());
                self.stats.warnings.push(warning);
                return Ok(());
            };
            let rel = match safe_rel_path(raw) {
                Ok(rel) if rel == top || rel.starts_with(&format!("{top}/")) => rel,
                _ => {
                    let warning = format!("skipped unsafe path from the old phone: {raw}");
                    self.stats.warnings.push(warning);
                    return Ok(());
                }
            };
            seen.insert(rel.clone());
            last = (e.size() > 0).then(|| rel.clone());
            if is_excluded(&rel, from.excludes) {
                self.stats.excluded += u64::from(!e.header().entry_type().is_dir());
                return Ok(());
            }
            if named {
                self.make_folders_above(&rel).map_err(EntryError::Write)?;
            }
            self.entry(e, top).map_err(EntryError::Write)?;
            // The rest of the old phone's stream is not needed: it ends here.
            match self.stats.stopped {
                true => Err(EntryError::Write(Error::Stopped)),
                false => Ok(()),
            }
        });
        let unopened = match phone_tar::sends_a_header_first(source) {
            true => self.not_opened(&copied, &seen, last)?,
            false => HashSet::new(),
        };
        match copied.end {
            Err(Error::Stopped) => Ok(ReadEnd::Done),
            // A lost phone: the next try reads it all again. A new phone that takes no more:
            // there is no use in reading on.
            Err(error)
                if !unopened.is_empty()
                    && !copied.not_written
                    && !matches!(error, Error::DeviceGone(_)) =>
            {
                Ok(ReadEnd::Again {
                    seen,
                    unopened,
                    error,
                })
            }
            Ok(out) => {
                if out.code != 0 {
                    self.not_read(&out.stderr, out.code, &unopened, top);
                }
                Ok(ReadEnd::Done)
            }
            // Tar sent nothing, and named only files that it could not read.
            Err(Error::Command { code, stderr, .. })
                if named && complaints(&stderr).is_some_and(|c| !c.is_empty()) =>
            {
                self.not_read(&stderr, code, &unopened, top);
                Ok(ReadEnd::Done)
            }
            Err(e) => Err(e),
        }
    }

    /// On Android 9 and 10: the files tar could not open, as `rel`, each with a warning. It
    /// sent their headers first, so what the new phone got for them, in this try or an earlier
    /// one, is not theirs: it is undone here, and deleted once the new phone's tar is done.
    /// `seen` and `last`: what came in this read, and the entry that came last.
    fn not_opened(
        &mut self,
        copied: &Copied,
        seen: &HashSet<String>,
        last: Option<String>,
    ) -> Result<HashSet<String>> {
        let mut unopened: HashSet<String> = copied
            .unopened
            .iter()
            .filter_map(|name| safe_rel_path(name).ok())
            .collect();
        // Also a name with a line break, which tar's message cannot be read for.
        let named = |path: &str| {
            let says = format!("can't open './{path}': ");
            unopened.contains(path) || copied.said.contains(&says)
        };
        // The archive broke right after this file, so its data was not its own, also when
        // what tar said about it was lost.
        let broke_after = last.filter(|_| copied.broke);
        let not_named = broke_after.clone().filter(|rel| !named(rel));
        // A phone that goes away can open nothing any more. That says nothing about a file
        // that only an earlier try sent.
        let goes_away = matches!(copied.end, Err(Error::DeviceGone(_)));
        let wrong = self.sent.got_wrong(|path| {
            broke_after.as_deref() == Some(path)
                || named(path) && (!goes_away || seen.contains(path))
        });
        let mut replaced: HashSet<String> = HashSet::new();
        let now = self.clock.now();
        for Wrong { path, from, size } in wrong {
            self.log.not_theirs(&path, now)?;
            let stats = &mut *self.stats;
            // A file of an earlier try that this one did not get to is not in its numbers.
            if stats.restored.contains(&path) {
                stats.files -= 1;
                stats.bytes -= size;
            }
            stats.restored.retain(|rel| *rel != path);
            stats
                .accepted
                .retain(|(_, rel, folder)| *folder || *rel != from);
            stats.renamed.retain(|r| r.to != path);
            self.renamed.remove(&path);
            if self.has_file(&path) {
                replaced.insert(from.clone());
            }
            unopened.insert(from);
        }
        unopened.extend(broke_after);
        let mut told: Vec<&String> = unopened.iter().collect();
        told.sort();
        for rel in told {
            let why = match not_named.as_ref() == Some(rel) {
                true => format!("did not send {rel} whole"),
                false => format!("could not open {rel}"),
            };
            let then = match self.has_its_own(rel) {
                true if replaced.contains(rel) => ", and the new phone's own version of it is lost",
                true => KEEPS_ITS_OWN,
                false => "",
            };
            let warning = format!("the old phone {why}, so it was not moved{then}");
            self.stats.warnings.push(warning);
        }
        Ok(unopened)
    }

    /// Did the new phone have a version of this file before the job that is no leftover of an
    /// earlier run?
    fn has_its_own(&self, rel: &str) -> bool {
        let new = new_path(rel, self.sdk);
        self.has_file(rel) || new.is_some_and(|new| self.has_file(&new))
    }

    /// The same for its path on the phone.
    fn has_file(&self, path: &str) -> bool {
        let key = self.sender.key(path);
        self.rules.on_phone.files.contains_key(&key) && !self.rules.cut_short.contains(&key)
    }

    /// The old phone sent nothing for this file; `why`.
    fn kept_out(&mut self, rel: &str, why: &str) {
        let own = self.has_its_own(rel);
        self.stats.conflicts += u64::from(own);
        let then = if own { KEEPS_ITS_OWN } else { "" };
        let warning = format!("the old phone {why}, so it was not moved{then}");
        self.stats.warnings.push(warning);
    }

    /// What the old phone's tar said about files it could not read: each by name, or all it
    /// said. `told`: named already.
    fn not_read(&mut self, stderr: &str, code: i32, told: &HashSet<String>, top: &str) {
        let Some(complaints) = complaints(stderr) else {
            self.stats.warnings.push(format!(
                "some files in {top} could not be read on the old phone (tar exit {code}): {}",
                one_line(stderr)
            ));
            return;
        };
        for (rel, why) in complaints {
            if told.contains(&rel) {
                continue;
            }
            match why {
                NotRead::Unopened => self.kept_out(&rel, &format!("could not open {rel}")),
                NotRead::Unread => self.kept_out(&rel, &format!("could not read {rel}")),
                NotRead::Gone => {
                    let warning = format!("{rel} was not moved: it is no longer on the old phone");
                    self.stats.warnings.push(warning);
                }
            }
        }
    }

    /// Sends the folders above `rel` that the new phone does not have yet.
    fn make_folders_above(&mut self, rel: &str) -> Result<()> {
        let now = self.clock.now().unwrap_or(0);
        for (i, _) in rel.match_indices('/') {
            let folder = &rel[..i];
            let key = self.key_of_place(folder, None);
            if !self.folders.contains(&key) && !self.rules.on_phone.folders.contains(&key) {
                self.send(
                    folder.to_string(),
                    now,
                    0o771,
                    EntryKind::Dir,
                    &mut io::empty(),
                )?;
            }
        }
        Ok(())
    }
}

/// Streams one folder into the phone's `tar -x`, then looks whether every file arrived. A
/// later try passes the same `sent` and sends only what is missing. `stats` is filled as it
/// goes, so it also says what was sent when the folder fails. `log` learns what is sent.
#[allow(clippy::too_many_arguments)]
pub fn restore(
    dev: &dyn Device,
    entries: Entries,
    rules: &RestoreRules,
    sent: &mut SentFiles,
    stats: &mut RestoreStats,
    progress: &mut dyn FnMut(u64),
    log: &mut dyn SendLog,
) -> Result<()> {
    let source = entries.source();
    if let Entries::Backup(series) = &entries {
        series.verify()?;
    }
    // That can take minutes, and the phone may have restarted meanwhile.
    if !takes_files(dev, MEDIA_TIMEOUT)? {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    // What an earlier try could not delete.
    delete_not_theirs(dev, sent)?;
    sent.look_again(dev)?;
    let folder = entries.folder()?;
    // `rules` are from before the job. Since then apps were installed, the checksums took
    // their time, or the phone was lost and used: an app may have made files of its own, and
    // those are the user's. So every try looks once more, until a file was sent.
    if let Some(folder) = folder.as_ref().filter(|_| sent.is_empty()) {
        sent.before = Rc::new(list_target(dev, folder)?);
    }
    let before = Rc::clone(&sent.before);
    // A file that changed since is no longer the one that an earlier restore left cut short.
    let mut cut_short = rules.cut_short.clone();
    cut_short.retain(|key| {
        let then = rules.on_phone.files.get(key);
        // Once a file was sent, `before` stays: a later try knows what is new from `sent`.
        let now = sent.new_on_phone(key);
        then == before.files.get(key) && now.is_none_or(|now| then == Some(&now))
    });
    let rules = &RestoreRules {
        on_phone: &before,
        cut_short: &cut_short,
        ..*rules
    };
    // Each try asks again: a phone just set up may get the right time meanwhile.
    let clock = &PhoneClock::read(dev)?;
    let from = clock.now();
    sent.started(from);
    let sdk = dev.info().sdk;
    if let Some(folder) = &folder {
        log.stream(new_path(folder, sdk).as_ref().unwrap_or(folder), from)?;
    }
    let mut sender = Sender::new(dev, STORAGE_ROOT, Target::SharedStorage, entries.source());
    // When data last went out: adb may notice a lost phone only much later, and a change
    // made in between is the user's.
    let mut moved = SystemTime::now();
    let (sending, blocked) = {
        let mut stream = Stream {
            sender: &mut sender,
            rules,
            sent: &mut *sent,
            stats: &mut *stats,
            progress,
            log: &mut *log,
            clock,
            moved: &mut moved,
            blocked: BlockedFolders::default(),
            time_noted: None,
            folders: HashSet::new(),
            sdk,
            renamed: HashSet::new(),
        };
        let sending = match (&entries, &folder) {
            (Entries::Backup(series), _) => stream.backup(*series),
            (Entries::Phone(from), Some(top)) => stream.phone(from, top),
            (Entries::Phone(_), None) => Ok(()),
            (Entries::Iphone(from), _) => stream.iphone(from),
        };
        (sending, stream.blocked)
    };
    stats.warnings.extend(blocked.warnings(sender.source()));
    let renamed = stats.renamed.iter().map(Renamed::warning);
    stats.warnings.extend(renamed);
    let ended = sending.map(|()| sender.finish());
    let until = clock.at(moved);
    sent.ended(until);
    // The end of the stream; without it the times noted while data flowed count.
    let _ = until.map(|t| log.until(t));
    let ended = sending_failed_or(ended, sent);
    // The new phone's tar is done. Also when the stream failed: then it may be the end.
    let deleted = delete_not_theirs(dev, sent);
    ended?;
    deleted?;
    let sizes = sent.check(dev)?;
    if sizes.broken.is_empty() {
        // Without this mark the next run looks at the stream as at one that broke: no
        // worse than without a log.
        let _ = log.whole();
    }
    stats.broken = sizes.broken;
    let (phone, done) = (source.phone(), source.done());
    stats.warnings.extend(
        sizes
            .grown
            .iter()
            .map(|path| format!("{path} has already changed on {phone} since it was {done}")),
    );
    // Every file that went out arrived; the others wait for the next run.
    if stats.stopped {
        return Err(Error::Stopped);
    }
    Ok(())
}

/// The end of a stream. When sending failed, the file being sent is not whole; when only the
/// end failed, only a lost phone leaves it open whether the last file arrived.
fn sending_failed_or(ended: Result<Result<()>>, sent: &mut SentFiles) -> Result<()> {
    let ended = ended?;
    if !matches!(ended, Err(Error::DeviceGone(_))) {
        sent.written();
    }
    ended
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::shared_storage::iphone::Photo;
    use crate::category::shared_storage::list_files;
    use crate::category::shared_storage::tests::{R, backup_of, phone};
    use crate::device::storage::storage_key;
    use crate::fake_phone::FakeDevice;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::format::{PartInfo, Password};
    use crate::iphone::IphoneBackup;
    use crate::iphone::test_backup::TestBackup;
    use crate::model::category::CategoryId;
    use crate::test_support::part_spec;
    use std::path::Path;

    fn restore(
        dev: &FakeDevice,
        root: &Path,
        parts: &[PartInfo],
        pw: Option<&Password>,
        existing: &PhoneFiles,
        conflict: Conflict,
    ) -> Result<RestoreStats> {
        let none = std::collections::HashSet::new();
        let rules = RestoreRules {
            on_phone: existing,
            conflict,
            space_left: u64::MAX,
            cut_short: &none,
            taken: &Taken::default(),
            stop: &StopFlag::default(),
        };
        let mut s = RestoreStats::default();
        super::restore(
            dev,
            Entries::Backup(SeriesReader::new(root, parts, pw)),
            &rules,
            &mut SentFiles::default(),
            &mut s,
            &mut |_| {},
            &mut (),
        )
        .map(|()| s)
    }

    /// Three photos in a backup of DCIM.
    fn three_photos(root: &Path) -> Vec<PartInfo> {
        let src = FakeDevice::android(34);
        for (i, name) in ["a", "b", "c"].iter().enumerate() {
            let data = vec![i as u8 + 1; 3_000];
            src.put_file(&format!("{R}/DCIM/{name}.jpg"), &data, 1);
        }
        backup_of(&src, root, "DCIM")
    }

    /// One try of a job that found nothing in DCIM when it began.
    fn one_try(
        dev: &FakeDevice,
        root: &Path,
        parts: &[PartInfo],
        sent: &mut SentFiles,
    ) -> Result<RestoreStats> {
        let rules = RestoreRules {
            on_phone: &PhoneFiles::default(),
            conflict: Conflict::KeepPhone,
            space_left: u64::MAX,
            cut_short: &HashSet::new(),
            taken: &Taken::default(),
            stop: &StopFlag::default(),
        };
        let mut stats = RestoreStats::default();
        let series = Entries::Backup(SeriesReader::new(root, parts, None));
        let progress = &mut |_| {};
        super::restore(dev, series, &rules, sent, &mut stats, progress, &mut ()).map(|()| stats)
    }

    /// Photos of an iPhone backup go straight from its files to the phone. One that the backup
    /// lacks does not keep back the others, and a second time nothing is sent.
    #[test]
    fn photos_of_an_iphone_arrive_once() {
        for password in [None, Some("pw")] {
            let tmp = tempfile::tempdir().unwrap();
            TestBackup::new()
                .file(CAMERA_ROLL, "Media/DCIM/1.HEIC", b"one", 1)
                .file(CAMERA_ROLL, "Media/DCIM/2.JPG", b"two", 1)
                .password(password)
                .write(tmp.path());
            let password = password.map(Password::new);
            let backup = IphoneBackup::open(tmp.path(), password.as_ref(), &StopFlag::default());
            let backup = backup.unwrap();
            let photo = |from: Option<&str>, to: &str| Photo {
                from: from.map(str::to_string),
                to: to.into(),
                taken: 1_600_000_000,
                bytes: 3,
            };
            let photos = [
                photo(Some("Media/DCIM/1.HEIC"), "DCIM/100APPLE/1.HEIC"),
                photo(Some("Media/DCIM/3.JPG"), "DCIM/100APPLE/3.JPG"),
                photo(None, "Pictures/iPhone originals/.nomedia"),
                photo(Some("Media/DCIM/2.JPG"), "Pictures/iPhone originals/2.JPG"),
            ];
            let dev = FakeDevice::android(34);
            let send = |folder: &str| {
                let entries = Entries::Iphone(IphoneFolder {
                    backup: &backup,
                    photos: &photos,
                    folder: folder.into(),
                });
                let rules = RestoreRules {
                    on_phone: &list_files(&dev, &[folder.to_string()]).unwrap(),
                    conflict: Conflict::KeepPhone,
                    space_left: u64::MAX,
                    cut_short: &HashSet::new(),
                    taken: &Taken::default(),
                    stop: &StopFlag::default(),
                };
                let (mut sent, mut stats) = (SentFiles::default(), RestoreStats::default());
                let progress = &mut |_| {};
                super::restore(
                    &dev,
                    entries,
                    &rules,
                    &mut sent,
                    &mut stats,
                    progress,
                    &mut (),
                )
                .unwrap();
                stats
            };
            let first = send("DCIM");
            assert_eq!((first.files, first.identical), (1, 0));
            assert_eq!(first.unread, ["DCIM/100APPLE/3.JPG"]);
            assert_eq!(send("Pictures").files, 2, "one is `.nomedia`");
            let file = |path: &str| dev.file(&format!("{R}/{path}"));
            let there = |data: &[u8]| Some((data.to_vec(), 1_600_000_000));
            assert_eq!(file("DCIM/100APPLE/1.HEIC"), there(b"one"));
            assert_eq!(file("Pictures/iPhone originals/2.JPG"), there(b"two"));
            assert_eq!(file("Pictures/iPhone originals/.nomedia"), there(b""));
            let again = (send("DCIM"), send("Pictures"));
            assert_eq!((again.0.files, again.0.identical), (0, 1));
            assert_eq!((again.1.files, again.1.identical), (0, 2));
        }
    }

    /// Files that are named one by one: a folder with a new name is sent once, before them.
    #[test]
    fn a_folder_with_a_new_name_is_sent_once() {
        let old = FakeDevice::android(29);
        for name in ["a", "b", "c"] {
            old.put_file(&format!("{R}/DCIM/Trip: Rome/{name}.jpg"), b"x", 1);
        }
        let new = FakeDevice::android(34);
        new.put_file(&format!("{R}/DCIM/mine.jpg"), b"mine", 1);
        let stats = move_folder(&old, &new, "DCIM", &[]).unwrap();
        let folders = stats.accepted.iter().filter(|(_, _, is_folder)| *is_folder);
        assert_eq!(folders.count(), 1, "{:#?}", stats.accepted);
        assert_eq!(stats.files, 3);
    }

    /// Moves one folder from `old` to `new` the way a transfer does.
    fn move_folder(
        old: &FakeDevice,
        new: &FakeDevice,
        folder: &str,
        excludes: &[String],
    ) -> Result<RestoreStats> {
        move_folder_with(
            old,
            new,
            folder,
            excludes,
            Conflict::KeepPhone,
            &HashSet::new(),
        )
    }

    /// The same with these rules: what to do with a file the new phone has in another
    /// version, and what an earlier run left cut short (by `storage_key`).
    fn move_folder_with(
        old: &FakeDevice,
        new: &FakeDevice,
        folder: &str,
        excludes: &[String],
        conflict: Conflict,
        cut_short: &HashSet<String>,
    ) -> Result<RestoreStats> {
        let on_phone = list_files(new, &[folder.to_string()]).unwrap();
        let rules = RestoreRules {
            on_phone: &on_phone,
            conflict,
            space_left: u64::MAX,
            cut_short,
            taken: &Taken::default(),
            stop: &StopFlag::default(),
        };
        let skips = PhoneSkips::default();
        let from = PhoneFolder {
            source: old,
            folder: folder.into(),
            excludes,
            skips: &skips,
        };
        let mut stats = RestoreStats::default();
        let entries = Entries::Phone(from);
        let progress = &mut |_| {};
        let sent = &mut SentFiles::default();
        super::restore(new, entries, &rules, sent, &mut stats, progress, &mut ()).map(|()| stats)
    }

    /// The `tar -c` commands the old phone got.
    fn reads(old: &FakeDevice) -> Vec<String> {
        let log = old.log().into_iter();
        log.filter(|c| c.starts_with("tar -c")).collect()
    }

    fn old_phone() -> FakeDevice {
        let old = FakeDevice::android(30).with_serial("OLD01");
        old.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        old.put_file(&format!("{R}/DCIM/odd/it's [1].jpg"), b"odd", 1_600_000_001);
        old
    }

    /// A folder the new phone does not have goes in one stream, with names and dates, and
    /// the old phone is only read.
    #[test]
    fn a_folder_moves_with_its_names_and_dates() {
        let old = old_phone();
        let new = FakeDevice::android(35).with_serial("NEW01");
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!((s.files, s.identical), (2, 0));
        for (path, data, mtime) in [
            ("DCIM/Camera/a.jpg", &b"jpeg-a"[..], 1_600_000_000),
            ("DCIM/odd/it's [1].jpg", b"odd", 1_600_000_001),
        ] {
            let got = new.file(&format!("{R}/{path}"));
            assert_eq!(got, Some((data.to_vec(), mtime)), "{path}");
        }
        let reads = reads(&old);
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert!(reads[0].ends_with(" ./DCIM"), "{reads:?}");
        let writes = old.log().into_iter().filter(|c| c.starts_with("tar -x"));
        assert_eq!(writes.count(), 0);
    }

    /// Files the new phone has already are not read again: only the others are named.
    #[test]
    fn only_what_the_new_phone_lacks_is_read() {
        let old = old_phone();
        let new = FakeDevice::android(35).with_serial("NEW01");
        new.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!((s.files, s.identical), (1, 1));
        let reads = reads(&old);
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert!(reads[0].contains("odd/it"), "{reads:?}");
        assert!(!reads[0].contains("a.jpg"), "{reads:?}");
        assert!(new.exists(&format!("{R}/DCIM/odd/it's [1].jpg")));
    }

    /// The names the old phone's `tar -c` commands got, and the bytes of files it sent.
    fn named_and_read(old: &FakeDevice, name: &str) -> (usize, u64) {
        let named = reads(old).iter().filter(|c| c.contains(name)).count();
        (named, old.bytes_read())
    }

    /// A file the new phone has in another version keeps that version: reading the old
    /// phone's copy over USB would be wasted, on every move (with app media restored from a
    /// cloud backup, gigabytes). It still counts and reads as kept.
    #[test]
    fn a_file_the_new_phone_keeps_is_not_read() {
        let old = old_phone();
        let new = FakeDevice::android(35).with_serial("NEW01");
        new.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"mine", 5);
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (1, 0, 1));
        assert_eq!(
            s.warnings,
            ["kept the phone's own DCIM/Camera/a.jpg (4 bytes; the old phone's is 6 bytes)"]
        );
        assert_eq!(
            new.file(&format!("{R}/DCIM/Camera/a.jpg")).unwrap().0,
            b"mine"
        );
        assert_eq!(named_and_read(&old, "a.jpg"), (0, 3), "{:?}", reads(&old));
        assert!(new.exists(&format!("{R}/DCIM/odd/it's [1].jpg")));
    }

    /// Bytes that are no text are shown as `�`, so two different names can look the same.
    /// Such a name is left out as before, and does not read as the new phone's own version.
    #[test]
    fn a_name_that_is_no_text_never_reads_as_kept() {
        let old = FakeDevice::android(29).with_serial("OLD01");
        let new = FakeDevice::android(29).with_serial("NEW01");
        old.put_file(&format!("{R}/DCIM/x1"), b"old one", 1_600_000_000);
        old.name_is_no_text(&format!("{R}/DCIM/x1"), b"b\xe4d.jpg");
        new.put_file(&format!("{R}/DCIM/x2"), b"another", 1_500_000_000);
        new.name_is_no_text(&format!("{R}/DCIM/x2"), b"b\xf6d.jpg");
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!((s.files, s.conflicts), (0, 0), "{s:?}");
        assert_eq!(
            s.warnings,
            ["skipped DCIM/b\u{fffd}d.jpg: its name is not valid text"]
        );
        assert_eq!(reads(&old), Vec::<String>::new());
    }

    /// Only the kept file differs: nothing is read at all.
    #[test]
    fn a_folder_with_only_kept_files_reads_nothing() {
        let old = old_phone();
        let new = FakeDevice::android(35).with_serial("NEW01");
        new.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"mine", 5);
        new.put_file(&format!("{R}/DCIM/odd/it's [1].jpg"), b"odd", 1_600_000_001);
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (0, 1, 1));
        assert_eq!(reads(&old), Vec::<String>::new());
    }

    /// With `--overwrite`, or when an earlier run of this move left the file cut short
    /// (phonehop's own), the old phone's version is read and replaces it, as before.
    #[test]
    fn a_file_that_is_replaced_is_still_read() {
        let key = |new: &FakeDevice| storage_key("DCIM/Camera/a.jpg", new.info().sdk);
        for (conflict, ours) in [(Conflict::Overwrite, false), (Conflict::KeepPhone, true)] {
            let old = old_phone();
            let new = FakeDevice::android(35).with_serial("NEW01");
            new.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpe", 5);
            let cut: HashSet<String> = ours.then(|| key(&new)).into_iter().collect();
            let s = move_folder_with(&old, &new, "DCIM", &[], conflict, &cut).unwrap();
            assert_eq!((s.files, s.conflicts), (2, 0), "{conflict:?}");
            let a = new.file(&format!("{R}/DCIM/Camera/a.jpg")).unwrap();
            assert_eq!(a, (b"jpeg-a".to_vec(), 1_600_000_000), "{conflict:?}");
            assert_eq!(named_and_read(&old, "a.jpg"), (1, 9), "{conflict:?}");
        }
    }

    /// A second move of the same folder reads no file at all.
    #[test]
    fn a_second_move_reads_nothing() {
        let old = old_phone();
        let new = FakeDevice::android(35).with_serial("NEW01");
        move_folder(&old, &new, "DCIM", &[]).unwrap();
        let before = reads(&old).len();
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!((s.files, s.identical), (0, 2));
        assert_eq!(reads(&old).len(), before);
    }

    /// Only files are named, so their folders are made first: tar on Android 9 and 10 does
    /// not make a missing folder for a file.
    #[test]
    fn a_folder_the_new_phone_lacks_is_made_for_its_files() {
        let old = old_phone();
        let new = FakeDevice::android(29).with_serial("NEW01");
        new.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        let s = move_folder(&old, &new, "DCIM", &[]).unwrap();
        assert_eq!(s.files, 1, "{s:?}");
        let got = new.file(&format!("{R}/DCIM/odd/it's [1].jpg"));
        assert_eq!(got, Some((b"odd".to_vec(), 1_600_000_001)));
    }

    /// The old phone went away during the stream: the error names it, not the new one.
    #[test]
    fn the_old_phone_going_away_is_named() {
        let old = old_phone();
        old.cut_next_backup_after(600);
        let new = FakeDevice::android(35).with_serial("NEW01");
        let r = move_folder(&old, &new, "DCIM", &[]);
        assert!(
            matches!(&r, Err(Error::DeviceGone(s)) if s == "OLD01"),
            "{r:?}"
        );
    }

    /// The new phone went away in the middle of a folder: the old phone's stream is given up
    /// on at once, not read to its end (adb would read all of it).
    #[test]
    fn the_new_phone_going_away_abandons_the_old_phones_stream() {
        let old = old_phone();
        old.put_file(
            &format!("{R}/DCIM/Camera/b.mp4"),
            &[7; 20_000],
            1_600_000_002,
        );
        let new = FakeDevice::android(35).with_serial("NEW01");
        new.cut_next_restore_after(3000);
        let r = move_folder(&old, &new, "DCIM", &[]);
        assert!(
            matches!(&r, Err(Error::DeviceGone(s)) if s == "NEW01"),
            "{r:?}"
        );
        let abandoned = old.abandoned();
        assert_eq!(abandoned.len(), 1, "{abandoned:?}");
        assert_eq!(abandoned, reads(&old), "the one stream");
        // A move that goes through ends the stream as usual.
        let other = FakeDevice::android(35).with_serial("NEW02");
        move_folder(&old, &other, "DCIM", &[]).unwrap();
        assert_eq!(old.abandoned().len(), 1);
    }

    /// What the rules leave out is not read either.
    #[test]
    fn excluded_files_are_not_read() {
        let old = old_phone();
        old.put_file(&format!("{R}/DCIM/Camera/x.tmp"), b"tmp", 1);
        let new = FakeDevice::android(35).with_serial("NEW01");
        let s = move_folder(&old, &new, "DCIM", &["DCIM/*.tmp".into()]).unwrap();
        assert_eq!((s.files, s.excluded), (2, 1));
        let reads = reads(&old);
        assert!(reads.iter().all(|c| !c.contains("x.tmp")), "{reads:?}");
        assert!(!new.exists(&format!("{R}/DCIM/Camera/x.tmp")));
    }

    /// A photo with this name was taken while phonehop waited for the phone.
    #[test]
    fn a_later_try_replaces_only_what_an_earlier_one_sent() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = three_photos(tmp.path());
        let dev = FakeDevice::android(34);
        dev.cut_next_restore_after(2 * 512 + 1_000);
        let mut sent = SentFiles::default();
        let first = one_try(&dev, tmp.path(), &parts, &mut sent);
        assert!(matches!(first, Err(Error::DeviceGone(_))));
        dev.wait_until_back(std::time::Duration::ZERO).unwrap();
        // This one was cut after its last byte: tar had no time to set its date, so it has
        // the time it was written.
        let written = crate::fake_phone::PARTIAL_MTIME;
        dev.put_file(&format!("{R}/DCIM/a.jpg"), &[9; 3_000], written);
        dev.put_file(&format!("{R}/DCIM/b.jpg"), b"new", 9);
        let stats = one_try(&dev, tmp.path(), &parts, &mut sent).unwrap();
        assert_eq!((stats.files, stats.conflicts), (2, 1), "{stats:?}");
        let file = |name: &str| dev.file(&format!("{R}/DCIM/{name}.jpg")).unwrap();
        assert!(file("a") == (vec![1; 3_000], 1));
        assert_eq!(file("b"), (b"new".to_vec(), 9));
        assert!(file("c") == (vec![3; 3_000], 1));
    }

    #[test]
    fn of_a_name_that_comes_twice_the_first_is_restored() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", CategoryId::Photos));
        for (path, data) in [
            ("DCIM/\u{fffd}", b"1"),
            ("DCIM/\u{fffd}", b"2"),
            ("DCIM/z", b"3"),
        ] {
            let entry = EntryMeta {
                path: path.into(),
                mtime: 1,
                mode: 0o660,
                kind: EntryKind::File { size: 1 },
            };
            w.append(&entry, &mut &data[..]).unwrap();
        }
        let parts = w.finish().unwrap();
        let dev = FakeDevice::android(34);
        let stats = one_try(&dev, tmp.path(), &parts, &mut SentFiles::default()).unwrap();
        assert_eq!((stats.files, stats.warnings.len()), (2, 1), "{stats:?}");
        assert!(stats.warnings[0].contains("twice"), "{stats:?}");
        let file = |name: &str| dev.file(&format!("{R}/DCIM/{name}")).unwrap().0;
        assert_eq!(
            (file("\u{fffd}"), file("z")),
            (b"1".to_vec(), b"3".to_vec())
        );
    }

    /// The first try broke in b.jpg, the second one before any file arrived: b.jpg is still
    /// this job's to finish in the third.
    #[test]
    fn a_file_cut_short_stays_ours_when_the_next_try_gets_nowhere() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = three_photos(tmp.path());
        let dev = FakeDevice::android(34);
        dev.cut_next_restore_after(3 * 512 + 3_072 + 512 + 1_000);
        dev.cut_next_restore_after(100);
        let mut sent = SentFiles::default();
        for _ in 0..2 {
            let r = one_try(&dev, tmp.path(), &parts, &mut sent);
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
            dev.wait_until_back(std::time::Duration::ZERO).unwrap();
        }
        let stats = one_try(&dev, tmp.path(), &parts, &mut sent).unwrap();
        assert_eq!(stats.conflicts, 0, "{stats:?}");
        let b = dev.file(&format!("{R}/DCIM/b.jpg")).unwrap();
        assert!(b == (vec![2; 3_000], 1), "{} bytes", b.0.len());
    }

    /// The time is noted with the first file of a stream, also when that file is empty.
    #[test]
    fn the_time_is_noted_with_the_first_file() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = hand_made(
            tmp.path(),
            &[
                ("DCIM", None),
                ("DCIM/empty", Some(b"")),
                ("DCIM/a", Some(b"abc")),
            ],
        );
        let dev = FakeDevice::android(34);
        let rules = RestoreRules {
            on_phone: &PhoneFiles::default(),
            conflict: Conflict::KeepPhone,
            space_left: u64::MAX,
            cut_short: &HashSet::new(),
            taken: &Taken::default(),
            stop: &StopFlag::default(),
        };
        let mut logged = Lines::default();
        let (mut sent, mut stats) = (SentFiles::default(), RestoreStats::default());
        let series = Entries::Backup(SeriesReader::new(tmp.path(), &parts, None));
        let progress = &mut |_| {};
        super::restore(
            &dev,
            series,
            &rules,
            &mut sent,
            &mut stats,
            progress,
            &mut logged,
        )
        .unwrap();
        assert!(logged.0[1].starts_with("file DCIM/empty"), "{logged:?}");
        assert!(logged.0[2].starts_with("until "), "{logged:?}");
    }

    /// adb notices a lost phone late (a laptop lid closed, Wi-Fi): the time noted at the end is
    /// when data last moved, not when the loss was noticed.
    #[test]
    fn the_end_of_a_stream_is_when_data_last_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = hand_made(tmp.path(), &[("DCIM", None), ("DCIM/a", Some(b"abc"))]);
        let dev = FakeDevice::android(34);
        let rules = RestoreRules {
            on_phone: &PhoneFiles::default(),
            conflict: Conflict::KeepPhone,
            space_left: u64::MAX,
            cut_short: &HashSet::new(),
            taken: &Taken::default(),
            stop: &StopFlag::default(),
        };
        let mut logged = Lines::default();
        let (mut sent, mut stats) = (SentFiles::default(), RestoreStats::default());
        let series = Entries::Backup(SeriesReader::new(tmp.path(), &parts, None));
        // The last bytes go out, then nothing moves for two seconds.
        let progress = &mut |_| std::thread::sleep(std::time::Duration::from_secs(2));
        super::restore(
            &dev,
            series,
            &rules,
            &mut sent,
            &mut stats,
            progress,
            &mut logged,
        )
        .unwrap();
        let times: Vec<u64> = logged
            .0
            .iter()
            .filter_map(|l| l.strip_prefix("until ")?.parse().ok())
            .collect();
        assert!(times.len() >= 2, "{logged:?}");
        assert!(times[times.len() - 1] <= times[0] + 1, "{times:?}");
    }

    /// The first try broke in b.jpg. The second one sent b.jpg and c.jpg into adb, but none
    /// of it arrived: b.jpg is still cut short, and the third try finishes it.
    #[test]
    fn a_file_the_next_try_did_not_reach_stays_ours() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = three_photos(tmp.path());
        let dev = FakeDevice::android(34);
        dev.cut_next_restore_after(2 * 512 + 3_072 + 512 + 1_000);
        dev.lose_next_restore_after(100);
        let mut sent = SentFiles::default();
        for _ in 0..2 {
            let r = one_try(&dev, tmp.path(), &parts, &mut sent);
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
            dev.wait_until_back(std::time::Duration::ZERO).unwrap();
        }
        let stats = one_try(&dev, tmp.path(), &parts, &mut sent).unwrap();
        assert_eq!(stats.conflicts, 0, "{stats:?}");
        let b = dev.file(&format!("{R}/DCIM/b.jpg")).unwrap();
        assert!(b == (vec![2; 3_000], 1), "{} bytes", b.0.len());
    }

    /// b.jpg was cut short in the first try; the user changed it while phonehop waited, once
    /// after the second try wrote it whole, once while it was still cut short. Both times it
    /// is the user's now.
    #[test]
    fn a_file_cut_short_once_and_changed_by_the_user_is_theirs() {
        let later = crate::fake_phone::PARTIAL_MTIME + 3_600;
        let in_b = 2 * 512 + 3_072 + 512 + 1_000;
        let in_c = 2 * 512 + 2 * (512 + 3_072) + 512 + 1_000;
        let rewrote_b = in_c - in_b + 512 + 3_072;
        // An edit dated within the stream's time counts too, once b.jpg was written whole.
        let older = 1_500_000_000;
        for (second_cut, edited) in [
            (rewrote_b, later),
            (rewrote_b, later - 3_600),
            (100, later),
            (100, older),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let parts = three_photos(tmp.path());
            let dev = FakeDevice::android(34);
            dev.cut_next_restore_after(in_b);
            dev.cut_next_restore_after(second_cut);
            let mut sent = SentFiles::default();
            for _ in 0..2 {
                let r = one_try(&dev, tmp.path(), &parts, &mut sent);
                assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
                dev.wait_until_back(std::time::Duration::ZERO).unwrap();
            }
            dev.put_file(&format!("{R}/DCIM/b.jpg"), b"mine", edited);
            let stats = one_try(&dev, tmp.path(), &parts, &mut sent).unwrap();
            assert_eq!(stats.conflicts, 1, "{second_cut}: {stats:?}");
            let b = dev.file(&format!("{R}/DCIM/b.jpg")).unwrap();
            assert_eq!(b, (b"mine".to_vec(), edited), "{second_cut}");
        }
    }

    /// Another folder of the backup put a file where this one has a folder.
    #[test]
    fn a_name_below_a_file_of_another_folder_is_refused() {
        let dev = FakeDevice::android(34);
        let sender = &Sender::new(&dev, R, Target::SharedStorage, Source::Backup);
        let mut taken = Taken::default();
        taken.add(&[("ä/x".into(), "Ä/x".into(), false)]);
        let why = taken.refuses(sender, "ä/x/y", "ä/x/y", false).unwrap();
        assert_eq!(why, "the backup has Ä/x as a file");
        assert_eq!(taken.refuses(sender, "ä", "ä", true), None);
        assert!(taken.refuses(sender, "ä/x", "ä/x", true).is_some());
    }

    /// adb took every file, but only the first one arrived.
    #[test]
    fn a_larger_file_than_the_one_sent_is_somebody_elses() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = three_photos(tmp.path());
        let dev = FakeDevice::android(34);
        dev.lose_next_restore_after(2 * 512 + 1_000);
        let mut sent = SentFiles::default();
        let first = one_try(&dev, tmp.path(), &parts, &mut sent);
        assert!(matches!(first, Err(Error::DeviceGone(_))));
        dev.wait_until_back(std::time::Duration::ZERO).unwrap();
        dev.put_file(&format!("{R}/DCIM/b.jpg"), &[8; 3_001], 9);
        let stats = one_try(&dev, tmp.path(), &parts, &mut sent).unwrap();
        assert_eq!((stats.files, stats.conflicts), (2, 1), "{stats:?}");
        assert!(stats.warnings[0].contains("DCIM/b.jpg"), "{stats:?}");
        assert!(stats.broken.is_empty(), "{stats:?}");
        let b = dev.file(&format!("{R}/DCIM/b.jpg")).unwrap();
        assert!(b == (vec![8; 3_001], 9));
    }

    /// A hand-made part for `series` holding one file entry at `path`.
    fn crafted_part(root: &Path, series: &str, path: &str) -> Vec<PartInfo> {
        let spec = part_spec(root, series, CategoryId::Files);
        let mut w = PartSeriesWriter::new(spec);
        let meta = EntryMeta {
            path: path.into(),
            mtime: 1,
            mode: 0o660,
            kind: EntryKind::File { size: 4 },
        };
        w.append(&meta, &mut &b"evil"[..]).unwrap();
        w.finish().unwrap()
    }

    #[test]
    fn a_tar_that_gives_up_midway_is_quoted() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        target.end_next_restore_after(600, 1);
        let err = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &PhoneFiles::default(),
            Conflict::KeepPhone,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("tar: write error"), "{err}");
    }

    #[test]
    fn files_the_journal_names_are_replaced_and_every_sent_file_is_logged() {
        let tmp = tempfile::tempdir().unwrap();
        let src = phone();
        let parts = backup_of(&src, tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jp", 1_900_000_000);
        let existing = list_files(&target, &["DCIM".into()]).unwrap();
        let replace: std::collections::HashSet<String> =
            ["dcim/camera/a.jpg".to_string()].into_iter().collect();
        let rules = RestoreRules {
            on_phone: &existing,
            conflict: Conflict::KeepPhone,
            space_left: u64::MAX,
            cut_short: &replace,
            taken: &Taken::default(),
            stop: &StopFlag::default(),
        };
        let mut s = RestoreStats::default();
        let mut logged = Lines::default();
        super::restore(
            &target,
            Entries::Backup(SeriesReader::new(tmp.path(), &parts, None)),
            &rules,
            &mut SentFiles::default(),
            &mut s,
            &mut |_| {},
            &mut logged,
        )
        .unwrap();
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/a.jpg")).unwrap().0,
            b"jpeg-a"
        );
        // The time is noted with the first file already, not only at the end: a run that is
        // killed has no end.
        let time = format!("until {}", crate::fake_phone::PARTIAL_MTIME);
        assert_eq!(logged.0[0], "stream DCIM");
        assert_eq!(
            logged.0[1],
            "file DCIM/Camera/a.jpg 6 1600000000 was Some((2, 1900000000))"
        );
        // Every file arrived whole: the stream says so last.
        assert_eq!(logged.0.len(), 5, "{logged:?}");
        assert!(
            logged.0[2..4].iter().all(|l| l.starts_with(&time[..14])),
            "{logged:?}"
        );
        assert_eq!(logged.0[4], "whole");
        assert_eq!(s.conflicts, 0);
    }

    /// What the old phone's tar says about files it did not send, as toybox words it.
    #[test]
    fn tar_complaints_name_each_file_and_why_or_nothing() {
        let read = |stderr: &str| {
            complaints(stderr).map(|found| {
                let found = found.into_iter().map(|(rel, why)| {
                    let why = match why {
                        NotRead::Unopened => "unopened",
                        NotRead::Gone => "gone",
                        NotRead::Unread => "unread",
                    };
                    format!("{rel} {why}")
                });
                found.collect::<Vec<_>>()
            })
        };
        let said = "tar: can't open './DCIM/a.jpg': Permission denied\n\
                    tar: ./DCIM/b.jpg: No such file or directory\n\
                    tar: No ./DCIM/c: Permission denied\n\
                    tar: ./DCIM/d's: e.jpg: I/O error\n";
        assert_eq!(
            read(said).unwrap(),
            [
                "DCIM/a.jpg unopened",
                "DCIM/b.jpg gone",
                "DCIM/c unread",
                "DCIM/d's: e.jpg unread"
            ]
        );
        assert_eq!(read(""), Some(Vec::new()));
        // Anything else, a name with a line break, or a path out of the storage: all of it
        // is said as it is.
        for odd in [
            "tar: short read\n",
            "something else\n",
            "tar: can't open './DCIM/a\nb.jpg': Permission denied\n",
            "tar: ./../x: Permission denied\n",
            "tar: /DCIM/x: Permission denied\n",
        ] {
            assert_eq!(read(odd), None, "{odd:?}");
        }
    }

    /// What a restore would write into its log.
    #[derive(Debug, Default)]
    struct Lines(Vec<String>);

    impl SendLog for Lines {
        fn stream(&mut self, folder: &str, _: Option<u64>) -> Result<()> {
            self.0.push(format!("stream {folder}"));
            Ok(())
        }
        fn whole(&mut self) -> Result<()> {
            self.0.push("whole".into());
            Ok(())
        }
        fn file(
            &mut self,
            path: &str,
            size: u64,
            mtime: u64,
            was: Option<(u64, u64)>,
        ) -> Result<()> {
            self.0
                .push(format!("file {path} {size} {mtime} was {was:?}"));
            Ok(())
        }
        fn until(&mut self, phone_secs: u64) -> Result<()> {
            self.0.push(format!("until {phone_secs}"));
            Ok(())
        }
        fn not_theirs(&mut self, path: &str, _: Option<u64>) -> Result<()> {
            self.0.push(format!("not theirs {path}"));
            Ok(())
        }
    }

    #[test]
    fn restore_round_trip_keeps_content_and_dates() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        let existing = list_files(&target, &["DCIM".into()]).unwrap();
        assert_eq!(existing, PhoneFiles::default());
        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (1, 0, 0));
        assert_eq!(s.restored, vec!["DCIM/Camera/a.jpg".to_string()]);
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/a.jpg")),
            Some((b"jpeg-a".to_vec(), 1_600_000_000))
        );
    }

    #[test]
    fn restore_skips_links_and_keeps_the_phone_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", CategoryId::Photos));
        let folder = EntryMeta {
            path: "DCIM".into(),
            mtime: 1,
            mode: 0o771,
            kind: EntryKind::Dir,
        };
        w.append(&folder, &mut std::io::empty()).unwrap();
        let link = EntryMeta {
            path: "DCIM/a.jpg".into(),
            mtime: 1,
            mode: 0o777,
            kind: EntryKind::Symlink {
                target: "b.jpg".into(),
            },
        };
        w.append(&link, &mut std::io::empty()).unwrap();
        let parts = w.finish().unwrap();
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/a.jpg"), b"mine", 1);
        let existing = list_files(&target, &["DCIM".into()]).unwrap();
        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!(target.file(&format!("{R}/DCIM/a.jpg")).unwrap().0, b"mine");
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    }

    #[test]
    fn restore_writes_only_inside_the_series_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
        for (series, path) in [
            ("media/DCIM", "Download/doc.pdf"),
            ("media/DCIM", "DCIMx/a.jpg"),
            ("media/Android", "Android/data/com.x/f"),
            ("media/android", "android/data/com.x/f"),
            ("media/ANDROID", "ANDROID/data/com.x/f"),
            ("media/And\u{ad}roid", "And\u{ad}roid/data/com.x/f"),
        ] {
            let dir = tmp.path().join(path.replace('/', "_"));
            let parts = crafted_part(&dir, series, path);
            let existing = list_files(&target, &["DCIM".into()]).unwrap();
            let r = restore(&target, &dir, &parts, None, &existing, Conflict::KeepPhone);
            assert!(
                matches!(r, Err(Error::UnsafePath(_))),
                "{series} {path}: {r:?}"
            );
        }
        assert_eq!(
            target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
            b"mine"
        );
        assert!(!target.exists(&format!("{R}/DCIMx/a.jpg")));
        assert!(!target.exists(&format!("{R}/Android/data/com.x/f")));
    }

    #[test]
    fn a_name_differing_only_in_case_counts_as_already_there() {
        // Shared storage is case-insensitive: writing report.pdf would replace Report.pdf.
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(34);
        src.put_file(&format!("{R}/Download/report.pdf"), b"from-backup", 5);
        let parts = backup_of(&src, tmp.path(), "Download");
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/Download/Report.pdf"), b"phone-own", 9);
        let existing = list_files(&target, &["Download".into()]).unwrap();
        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.conflicts), (0, 1));
        assert!(!target.exists(&format!("{R}/Download/report.pdf")));
    }

    #[test]
    fn existing_files_are_skipped_or_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let src = phone();
        src.put_file(&format!("{R}/DCIM/Camera/same.jpg"), b"same", 5);
        src.put_file(&format!("{R}/DCIM/Camera/diff.jpg"), b"from-backup", 5);
        let parts = backup_of(&src, tmp.path(), "DCIM");

        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/Camera/same.jpg"), b"same", 5);
        target.put_file(&format!("{R}/DCIM/Camera/diff.jpg"), b"phone-own", 9);
        let existing = list_files(&target, &["DCIM".into(), "Missing".into()]).unwrap();
        assert_eq!(existing.files.get("dcim/camera/same.jpg"), Some(&(4, 5)));

        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (1, 1, 1));
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/diff.jpg")).unwrap().0,
            b"phone-own"
        );

        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::Overwrite,
        )
        .unwrap();
        // The file that the first restore sent is on the phone now, whatever `existing` says.
        assert_eq!((s.files, s.identical, s.conflicts), (1, 2, 0));
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/diff.jpg")).unwrap().0,
            b"from-backup"
        );
    }

    #[test]
    fn damaged_part_is_refused_before_touching_the_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let p = tmp.path().join(&parts[0].path);
        let mut b = std::fs::read(&p).unwrap();
        b[10] ^= 1;
        std::fs::write(&p, b).unwrap();
        let target = FakeDevice::android(34);
        let r = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &PhoneFiles::default(),
            Conflict::KeepPhone,
        );
        assert!(matches!(r, Err(Error::Checksum(_))));
        assert!(target.log().iter().all(|c| !c.starts_with("tar -x")));
    }
    /// A tar archive with one file, as the data of a file: a phone's tar that reads on where
    /// this data starts takes it for the next entry.
    fn archive_inside(path: &str) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(4);
        h.set_mode(0o660);
        b.append_data(&mut h, path, &b"evil"[..]).unwrap();
        b.into_inner().unwrap()
    }

    /// Parts as a hand-made backup could hold them.
    fn hand_made(root: &Path, entries: &[(&str, Option<&[u8]>)]) -> Vec<PartInfo> {
        let mut w = PartSeriesWriter::new(part_spec(root, "media/DCIM", CategoryId::Photos));
        for (path, data) in entries {
            let kind = data.map_or(EntryKind::Dir, |d| EntryKind::File {
                size: d.len() as u64,
            });
            let meta = EntryMeta {
                path: path.to_string(),
                mtime: 5,
                mode: 0o660,
                kind,
            };
            w.append(&meta, &mut data.unwrap_or_default()).unwrap();
        }
        w.finish().unwrap()
    }

    /// Restores what `parts` hold of DCIM to a phone that is looked at first, as a job does.
    fn restore_dcim(
        dev: &FakeDevice,
        root: &Path,
        parts: &[PartInfo],
        conflict: Conflict,
    ) -> Result<RestoreStats> {
        let on_phone = list_files(dev, &["DCIM".into()]).unwrap();
        restore(dev, root, parts, None, &on_phone, conflict)
    }

    #[test]
    fn nothing_to_send_starts_no_tar() {
        // A file in the storage itself, not in a folder: its series has no other entry.
        let tmp = tempfile::tempdir().unwrap();
        let dev = phone();
        let parts = backup_of(&dev, tmp.path(), "notes.txt");
        let on_phone = list_files(&dev, &["notes.txt".into()]).unwrap();
        let s = restore(
            &dev,
            tmp.path(),
            &parts,
            None,
            &on_phone,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.identical), (0, 1));
        assert!(dev.log().iter().all(|c| !c.starts_with("tar -x")));
    }

    #[test]
    fn a_restore_the_phone_does_not_confirm_is_a_lost_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        target.lose_next_restore_after(0);
        let r = restore_dcim(&target, tmp.path(), &parts, Conflict::KeepPhone);
        assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
    }

    #[test]
    fn a_hand_made_backup_cannot_pass_a_files_data_off_as_entries() {
        let inside = archive_inside("Android/data/com.x/evil");
        for sdk in [28, 29, 30, 34] {
            for entries in [
                // Below a file sent before, and a file where a folder was sent before.
                &[
                    ("DCIM/f", Some(&b"1"[..])),
                    ("DCIM/f/x/y", Some(inside.as_slice())),
                ][..],
                &[
                    ("DCIM/f/x", Some(&b"1"[..])),
                    ("DCIM/f", Some(inside.as_slice())),
                ],
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let parts = hand_made(tmp.path(), entries);
                let target = FakeDevice::android(sdk);
                let stats = restore_dcim(&target, tmp.path(), &parts, Conflict::KeepPhone).unwrap();
                assert_eq!((stats.files, stats.warnings.len()), (1, 1), "{stats:?}");
                let evil = format!("{R}/Android/data/com.x/evil");
                assert!(!target.exists(&evil), "{sdk}");
            }
        }
    }

    #[test]
    fn a_file_never_takes_the_place_of_a_folder_on_the_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = hand_made(
            tmp.path(),
            &[
                ("DCIM", None),
                ("DCIM/plan", Some(b"a file")),
                ("DCIM/z.jpg", Some(b"photo")),
            ],
        );
        for sdk in [28, 30, 31, 34] {
            for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
                for in_it in [None, Some("DCIM/PLAN/mine.txt")] {
                    let target = FakeDevice::android(sdk);
                    target.put_dir(&format!("{R}/DCIM/PLAN"), 1);
                    if let Some(file) = in_it {
                        target.put_file(&format!("{R}/{file}"), b"mine", 1);
                    }
                    let s = restore_dcim(&target, tmp.path(), &parts, conflict).unwrap();
                    assert_eq!((s.files, s.conflicts), (1, 1), "{sdk} {in_it:?}");
                    assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
                    assert!(s.warnings[0].contains("DCIM/plan"), "{:?}", s.warnings);
                    assert!(target.exists(&format!("{R}/DCIM/PLAN")));
                    assert!(target.exists(&format!("{R}/DCIM/z.jpg")));
                    if let Some(file) = in_it {
                        assert!(target.exists(&format!("{R}/{file}")));
                    }
                }
            }
        }
    }

    #[test]
    fn a_folder_never_deletes_a_file_on_the_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = hand_made(
            tmp.path(),
            &[
                ("DCIM", None),
                ("DCIM/plan", None),
                ("DCIM/plan/sub", None),
                ("DCIM/plan/sub/a.jpg", Some(b"a")),
                ("DCIM/plan/b.jpg", Some(b"b")),
                ("DCIM/z.jpg", Some(b"photo")),
            ],
        );
        for sdk in [28, 30, 34] {
            for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
                let target = FakeDevice::android(sdk);
                target.put_file(&format!("{R}/DCIM/Plan"), b"mine", 1);
                let s = restore_dcim(&target, tmp.path(), &parts, conflict).unwrap();
                assert_eq!((s.files, s.conflicts), (1, 2), "{sdk}");
                assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
                assert!(
                    s.warnings[0].contains("DCIM/plan") && s.warnings[0].contains("2 files"),
                    "{:?}",
                    s.warnings
                );
                let mine = target.file(&format!("{R}/DCIM/Plan"));
                assert_eq!(mine, Some((b"mine".to_vec(), 1)), "{sdk}");
                assert!(target.exists(&format!("{R}/DCIM/z.jpg")));
            }
        }
    }
}
