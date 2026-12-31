//! Photos & videos, Files & downloads and App media: everything under /storage/emulated/0,
//! but of Android/ only Android/media.

use std::collections::{HashMap, HashSet};

use crate::category::phone_tar::is_going_away;
use crate::device::cmd::Cmd;
use crate::device::listing::{list_names, whole_answer};
use crate::device::parse::{
    LIST_FILES, LIST_FOLDERS, du_sizes, parse_names, parse_paths, parse_stat_listing,
    says_only_gone,
};
use crate::device::storage::storage_key;
use crate::device::{Device, STORAGE_ROOT};
use crate::model::category::{CategoryId, classify};
use crate::{Error, Result};

mod app_media;
mod backup;
mod exclude;
mod export;
pub mod gallery;
pub mod iphone;
mod names;
mod restore;
mod resume;
mod sent;

pub use app_media::{AppMedia, list_app_media, measure_app_media};
pub use backup::backup;
pub use exclude::{
    PhoneSkips, exact_rule, excludes_all_below, plan_excludes, rule_covers_all_below,
};
pub use export::export;
pub use names::new_path;
pub use restore::{
    Conflict, Entries, IphoneFolder, PhoneFolder, RestoreRules, RestoreStats, SendLog, Taken,
    restore,
};
pub use resume::resume;
pub use sent::SentFiles;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopFolder {
    /// Its path below the storage: `DCIM`, or `Android/media/<app>`.
    pub name: String,
    pub category: CategoryId,
    pub bytes: u64,
}

fn no_storage_yet() -> Error {
    Error::PhoneNotReady(
        "the phone shows no folder at all, as if it was still locked: unlock it, then run this again"
            .into(),
    )
}

pub fn list_top_folders(dev: &dyn Device) -> Result<Vec<TopFolder>> {
    let (list, out) = whole_answer(dev, list_names(STORAGE_ROOT))?;
    out.check(&list_names(STORAGE_ROOT))?;
    let names = parse_names(&list, STORAGE_ROOT);
    // Android makes some folders itself, on every phone.
    if names.is_empty() {
        return Err(no_storage_yet());
    }
    let folder = |name: String| {
        classify(&name).map(|category| TopFolder {
            name,
            category,
            bytes: 0,
        })
    };
    let mut folders: Vec<TopFolder> = names.into_iter().filter_map(folder).collect();
    measure(dev, &mut folders)?;
    Ok(folders)
}

/// Asks the phone for the size of each folder, all with one `du`.
fn measure(dev: &dyn Device, folders: &mut [TopFolder]) -> Result<()> {
    if folders.is_empty() {
        return Ok(());
    }
    let path = |f: &TopFolder| format!("{STORAGE_ROOT}/{}", f.name);
    let paths: Vec<String> = folders.iter().map(path).collect();
    let du = Cmd::new("du").args(["-s", "-k"]).args(paths.clone());
    // du exits non-zero when a subfolder is unreadable but still prints totals.
    let out = dev.run(&du)?;
    let sizes = du_sizes(&String::from_utf8_lossy(&out.stdout), &paths);
    for (f, path) in folders.iter_mut().zip(&paths) {
        f.bytes = sizes.get(path).map_or(0, |kb| kb * 1024);
    }
    Ok(())
}

/// What shared storage holds, by `storage_key`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PhoneFiles {
    /// Size and time of each file.
    pub files: HashMap<String, (u64, u64)>,
    pub folders: HashSet<String>,
}

impl PhoneFiles {
    pub fn extend(&mut self, more: PhoneFiles) {
        self.files.extend(more.files);
        self.folders.extend(more.folders);
    }
}

/// `find <folder> <what>`, the whole answer; None when the phone has no such folder.
/// Only a whole list can say what the phone does not have: a restore would replace files
/// that are missing from a list that stopped early. The phone ends its answer with a mark
/// and `find`'s exit code; an answer without the mark was cut off.
///
/// A storage that stopped and is back when phonehop asks also makes `find` call files missing.
/// So when it does, it looks once more: what is missing twice, with a usable phone in between,
/// is missing. A file that an app deletes between the two looks can still be in the list.
fn find(dev: &dyn Device, top: &str, what: &[&str]) -> Result<Option<String>> {
    let first = match find_once(dev, top, what)? {
        Found::Whole(list) => return Ok(Some(list)),
        Found::Gaps(list) => Some(list),
        Found::Missing => None,
    };
    Ok(match find_once(dev, top, what)? {
        Found::Whole(list) => Some(list),
        // The storage may have stopped only now: what the first look saw is there, too. For a
        // file in both lists, the later line counts.
        Found::Gaps(list) => Some(first.unwrap_or_default() + &list),
        Found::Missing => first,
    })
}

enum Found {
    Whole(String),
    /// Without files that were gone when `find` came to them.
    Gaps(String),
    /// The phone has no such folder.
    Missing,
}

fn find_once(dev: &dyn Device, top: &str, what: &[&str]) -> Result<Found> {
    let cmd = Cmd::new("find")
        .arg(format!("{STORAGE_ROOT}/{top}"))
        .args(what.iter().copied())
        .end_marked();
    let o = dev.run(&cmd)?;
    let failed = |code: i32| Error::Command {
        cmd: cmd.render(),
        code,
        stderr: o.stderr.clone(),
    };
    let Some((list, code)) = o.end_mark() else {
        // adb before 35.0.1 lost the phone and did not say so.
        if o.code == 0 {
            return Err(Error::DeviceGone(dev.info().serial.clone()));
        }
        return Err(failed(o.code));
    };
    // A storage that stops makes every folder look missing: that is no empty phone.
    if code != 0 && is_going_away(dev, &o)? {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    match code {
        0 => Ok(Found::Whole(list)),
        // No such folder; any other complaint is an error, also with an empty list.
        _ if list.is_empty() && says_only_gone(&o.stderr) => Ok(Found::Missing),
        // An app deleted a file while `find` listed the folder: `find` went on to its end.
        1 if says_only_gone(&o.stderr) => Ok(Found::Gaps(list)),
        // Anything else (permission, a broken file system).
        code => Err(failed(code)),
    }
}

/// Path as the phone compares it → size and time, of each file in this folder;
/// None when the phone has no such folder.
fn find_files(dev: &dyn Device, top: &str) -> Result<Option<HashMap<String, (u64, u64)>>> {
    let sdk = dev.info().sdk;
    let prefix = format!("{STORAGE_ROOT}/");
    let Some(listing) = find(dev, top, &LIST_FILES)? else {
        return Ok(None);
    };
    let mut files: HashMap<String, (u64, u64)> = HashMap::new();
    for s in parse_stat_listing(&listing) {
        let Some(rel) = s.path.strip_prefix(&prefix) else {
            continue;
        };
        // Two names the phone keeps apart may have one key: the larger file counts, so the
        // answer does not depend on the order. Either way the backup's file is then not
        // taken for one the phone has, unless it is the same.
        let state = files.entry(storage_key(rel, sdk)).or_default();
        *state = (*state).max((s.size, s.mtime));
    }
    Ok(Some(files))
}

/// Each file in this folder of the phone: its path below the storage as the phone has it, its
/// size and time. Empty when the phone has no such folder.
pub fn list_paths(dev: &dyn Device, top: &str) -> Result<Vec<(String, u64, u64)>> {
    let prefix = format!("{STORAGE_ROOT}/");
    let listing = find(dev, top, &LIST_FILES)?.unwrap_or_default();
    let files = parse_stat_listing(&listing).into_iter().filter_map(|s| {
        let rel = s.path.strip_prefix(&prefix)?.to_string();
        Some((rel, s.size, s.mtime))
    });
    Ok(files.collect())
}

/// What the phone has where a restore of this folder puts its files: in the folder itself and,
/// when the phone refuses its name, in the one with the new name, too.
pub fn list_target(dev: &dyn Device, folder: &str) -> Result<PhoneFiles> {
    let new = new_path(folder, dev.info().sdk);
    let folders: Vec<String> = new.into_iter().chain([folder.to_string()]).collect();
    list_files(dev, &folders)
}

/// The files and folders in these folders of the phone.
pub fn list_files(dev: &dyn Device, folders: &[String]) -> Result<PhoneFiles> {
    let sdk = dev.info().sdk;
    let mut found = PhoneFiles::default();
    let prefix = format!("{STORAGE_ROOT}/");
    for top in folders {
        let Some(files) = find_files(dev, top)? else {
            continue;
        };
        found.files.extend(files);
        let folders = find(dev, top, &LIST_FOLDERS)?.unwrap_or_default();
        found.folders.extend(
            parse_paths(&folders)
                .filter_map(|path| path.strip_prefix(&prefix))
                .map(|rel| storage_key(rel, sdk)),
        );
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::shared_storage::backup::BackupStats;
    use crate::fake_phone::FakeDevice;
    use crate::format::PartInfo;
    use crate::format::part_reader::open_part;
    use crate::format::part_writer::{PartSeriesWriter, PartSeriesWriter as Writer};
    use crate::test_support::part_spec;
    use std::path::Path;

    pub(super) const R: &str = STORAGE_ROOT;

    pub(super) fn phone() -> FakeDevice {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        d.put_file(&format!("{R}/DCIM/.thumbnails/t.jpg"), b"t", 1);
        d.put_file(&format!("{R}/DCIM/x/.trashed-1700000000-b.jpg"), b"b", 1);
        d.put_file(
            &format!("{R}/Download/doc.pdf"),
            &[7u8; 3000],
            1_600_000_001,
        );
        d.put_file(&format!("{R}/notes.txt"), b"n", 1);
        d.put_file(&format!("{R}/Android/data/com.x/f"), b"f", 1);
        d
    }

    /// The phone was lost before it could answer, and its adb did not say so.
    #[test]
    fn a_lost_list_of_folders_is_not_an_empty_phone() {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/a.jpg"), b"a", 1);
        d.cut_next_answer_to(&format!("find {R} -mindepth"), 0, 0);
        assert!(list_top_folders(&d).is_err());
        assert_eq!(list_top_folders(&d).unwrap().len(), 1);
    }

    /// An unlocked phone has folders there that Android made, if not always `Android`.
    #[test]
    fn a_storage_without_any_folder_is_not_an_empty_phone() {
        let d = FakeDevice::android(34);
        assert_eq!(list_top_folders(&d).unwrap(), vec![]);
        d.lock();
        let err = list_top_folders(&d).unwrap_err();
        assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
    }

    #[test]
    fn scan_lists_top_folders_with_sizes() {
        let folders = list_top_folders(&phone()).unwrap();
        let names: Vec<(&str, CategoryId, u64)> = folders
            .iter()
            .map(|t| (t.name.as_str(), t.category, t.bytes))
            .collect();
        assert_eq!(
            names,
            vec![
                ("DCIM", CategoryId::Photos, 1024),
                ("Download", CategoryId::Files, 3 * 1024),
                ("notes.txt", CategoryId::Files, 1024),
            ]
        );
    }

    /// A name can hold everything but `/` and a NUL byte.
    #[test]
    fn a_folder_with_an_odd_name_is_one_folder_with_its_size() {
        for sdk in [28, 34] {
            let d = FakeDevice::android(sdk);
            let names = [
                " ",
                " a ",
                "DCIM",
                "DCIM\nMovies",
                "a\n7\tb",
                "b\r",
                "b\r\n",
            ];
            for name in names {
                d.put_file(&format!("{R}/{name}/x.jpg"), &[1; 1500], 1);
            }
            let mut found: Vec<(String, u64)> = list_top_folders(&d)
                .unwrap()
                .into_iter()
                .map(|t| (t.name, t.bytes))
                .collect();
            found.sort();
            assert_eq!(found, names.map(|n| (n.to_string(), 2048)), "{sdk}");
        }
    }

    #[test]
    fn a_folder_with_a_line_break_in_its_name_is_found_below() {
        let d = with_files(&["DCIM/a\nb/c\r/1.jpg"]);
        let mut found: Vec<String> = list_files(&d, &["DCIM".into()])
            .unwrap()
            .folders
            .into_iter()
            .collect();
        found.sort();
        assert_eq!(found, ["dcim", "dcim/a\nb", "dcim/a\nb/c\r"]);
    }

    /// Backs up one top folder the way a job does; returns its stats, the paths of the files
    /// in the backup, the planned size and the tar commands sent to the phone.
    pub(super) fn back_up(
        dev: &FakeDevice,
        top: &str,
        excludes: &[&str],
    ) -> (BackupStats, Vec<String>, u64, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let excludes: Vec<String> = excludes.iter().map(|s| s.to_string()).collect();
        let top = TopFolder {
            name: top.into(),
            category: CategoryId::Files,
            bytes: 999,
        };
        let (bytes, skips) = plan_excludes(dev, &top, &excludes).unwrap();
        let mut w = PartSeriesWriter::new(part_spec(
            tmp.path(),
            &format!("media/{}", top.name),
            CategoryId::Files,
        ));
        let stats = backup(dev, &top, &mut w, &excludes, &skips, &mut |_| {}).unwrap();
        let mut files = Vec::new();
        for p in w.finish().unwrap() {
            let mut ar = open_part(tmp.path(), &p, None).unwrap();
            for e in ar.entries().unwrap() {
                let e = e.unwrap();
                if e.header().entry_type().is_file() {
                    files.push(e.path().unwrap().to_string_lossy().to_string());
                }
            }
        }
        files.sort();
        let tars = dev
            .log()
            .into_iter()
            .filter(|c| c.starts_with("tar "))
            .collect();
        (stats, files, bytes, tars)
    }

    pub(super) fn with_files(paths: &[&str]) -> FakeDevice {
        let d = FakeDevice::android(34);
        for p in paths {
            d.put_file(&format!("{R}/{p}"), b"12345", 1);
        }
        d
    }

    pub(super) fn backup_of(dev: &FakeDevice, root: &Path, name: &str) -> Vec<PartInfo> {
        let spec = part_spec(root, &format!("media/{name}"), CategoryId::Photos);
        let mut w = Writer::new(spec);
        let top = TopFolder {
            name: name.into(),
            category: CategoryId::Photos,
            bytes: 0,
        };
        backup(dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |_| {}).unwrap();
        w.finish().unwrap()
    }

    /// Two names the phone keeps apart are one name to phonehop, which folds more: it takes
    /// the larger file, whatever the order `find` gives them in.
    #[test]
    fn two_names_with_one_key_are_compared_the_same_way_every_time() {
        for larger in ["Download/ab.txt", "Download/a\u{ad}b.txt"] {
            let d = FakeDevice::android(34);
            for name in ["Download/ab.txt", "Download/a\u{ad}b.txt"] {
                let data: &[u8] = if name == larger { b"123456" } else { b"123" };
                d.put_file(&format!("{R}/{name}"), data, 5);
            }
            let found = list_files(&d, &["Download".into()]).unwrap();
            assert_eq!(
                found.files.get("download/ab.txt"),
                Some(&(6, 5)),
                "{larger:?}"
            );
        }
    }

    /// The answer to `find` stops after the first file: adb lost the phone, and before
    /// 35.0.1 it still ends with 0.
    #[test]
    fn a_listing_that_stops_early_is_never_taken_for_the_whole_folder() {
        for code in [0, 1, 255] {
            let d = FakeDevice::android(34);
            d.put_file(&format!("{R}/DCIM/a.jpg"), b"a", 1);
            d.put_file(&format!("{R}/DCIM/b.jpg"), b"b", 1);
            let first_line = format!("1 1 {R}/DCIM/a.jpg//\n").len();
            d.cut_next_answer_to("find", first_line, code);
            let listed = list_files(&d, &["DCIM".into()]);
            assert!(listed.is_err(), "{code}: {listed:?}");
            // With exit 0 only a lost phone explains it: that is tried again.
            let lost = matches!(listed, Err(Error::DeviceGone(_)));
            assert_eq!(lost, code == 0, "{code}: {listed:?}");
            assert_eq!(list_files(&d, &["DCIM".into()]).unwrap().files.len(), 2);
        }
    }

    /// `stat` finds a file gone that `find` just saw, and `find` ends with 1: the rest of the
    /// list is whole.
    #[test]
    fn a_file_that_vanishes_while_listed_leaves_the_list_whole() {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/a.jpg"), b"a", 1);
        d.put_file(&format!("{R}/DCIM/b.jpg"), b"b", 1);
        d.vanishes_while_listed(&format!("{R}/DCIM/b.jpg"));
        let found = list_files(&d, &["DCIM".into()]).unwrap();
        let mut keys: Vec<&String> = found.files.keys().collect();
        keys.sort();
        assert_eq!(keys, ["dcim/a.jpg"]);
        // What the phone says about a name with a line break is one message.
        let d = with_files(&["DCIM/a.jpg", "DCIM/b\nc.jpg"]);
        d.vanishes_while_listed(&format!("{R}/DCIM/b\nc.jpg"));
        let found = list_files(&d, &["DCIM".into()]).unwrap();
        assert_eq!(found.files.len(), 1);
        // The same, but the answer is cut after its first file: that is no whole list.
        let d = FakeDevice::android(34);
        for name in ["a", "b", "c"] {
            d.put_file(&format!("{R}/DCIM/{name}.jpg"), b"x", 1);
        }
        d.vanishes_while_listed(&format!("{R}/DCIM/c.jpg"));
        let first_line = format!("1 1 {R}/DCIM/a.jpg//\n").len();
        d.cut_next_answer_to("find", first_line, 1);
        let listed = list_files(&d, &["DCIM".into()]);
        assert!(listed.is_err(), "{listed:?}");
    }

    /// `find` could not read a folder: what it lists is not the whole folder, whatever else
    /// it says, and an empty answer is not a folder the phone does not have.
    #[test]
    fn a_folder_find_may_not_read_is_an_error() {
        let refused = format!("find: '{R}/DCIM/x': Permission denied\n");
        let gone = format!("stat: '{R}/DCIM/y': No such file or directory\n");
        for (files, says) in [(true, refused.clone()), (false, format!("{gone}{refused}"))] {
            let d = FakeDevice::android(34);
            d.put_dir(&format!("{R}/DCIM"), 1);
            if files {
                d.put_file(&format!("{R}/DCIM/a.jpg"), b"a", 1);
            }
            d.find_also_says(&says);
            let listed = list_files(&d, &["DCIM".into()]);
            assert!(listed.is_err(), "{files}: {listed:?}");
        }
    }

    #[test]
    fn a_failed_listing_is_an_error_not_an_empty_folder() {
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/Camera/mine.jpg"), b"mine", 1);
        // What AdbDevice::run returns when `find` outlives its timeout.
        target.fail_next_run(-1, "timed out");
        assert!(list_files(&target, &["DCIM".into()]).is_err());
    }
}
