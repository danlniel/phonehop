//! Replaces an app's data with the backup's.

use std::collections::HashMap;

use crate::category::app_data::{DataFolder, DataStats, find_replaceable, force_stop, need_root};
use crate::category::phone_tar::{self, Sender, Target, check_sizes, name_broken};
use crate::counting_reader::CountingReader;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::framework::{MEDIA_TIMEOUT, takes_files};
use crate::device::parse::{LIST_FILES, du_sum_below, parse_stat_listing};
use crate::device::root_shell::{root_cmd, run_ok};
use crate::device::storage::{RESTORE_RESERVE_BYTES, free_space_if_told};
use crate::error::one_line;
use crate::format::part_reader::SeriesReader;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::journal::{Change, Journal};
use crate::model::source::Source;
use crate::{Error, Result};

/// Lower uids belong to Android itself (settings, phone, SMS database). Apps, also those a
/// phone comes with, start here.
const FIRST_APP_UID: u32 = 10_000;

/// `stat -c '%u %g' <path>`; None when the path does not exist. Every other failure is an
/// error: a refused root must not look like an app that is not installed.
fn owner_of(dev: &dyn Device, path: &str) -> Result<Option<(u32, u32)>> {
    let st = dev.run(&root_cmd("stat", &["-c", "%u %g", path]))?;
    if st.code != 0 && st.stderr.contains("No such file or directory") {
        return Ok(None);
    }
    let text = st.text();
    if st.code == 0 && !text.ends_with('\n') {
        // Not the whole answer: half a number would be somebody else.
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let mut it = text.split_whitespace().map(str::parse::<u32>);
    match (st.code, it.next(), it.next(), it.next()) {
        (0, Some(Ok(u)), Some(Ok(g)), None) => Ok(Some((u, g))),
        _ => Err(Error::Phone(format!(
            "the owner of {path} could not be read: {}",
            one_line(&format!("{text}{}", st.stderr))
        ))),
    }
}

struct OpenFolder<'a> {
    loc: DataFolder,
    folder: String,
    owner: String,
    sender: Sender<'a>,
    /// Path and size of every file sent.
    files: Vec<(String, u64)>,
    /// Where the data comes from: the texts name the restore or the move.
    source: Source,
}

fn start_location<'a>(
    dev: &'a dyn Device,
    pkg: &str,
    app_uid: u32,
    loc: DataFolder,
    source: Source,
) -> Result<OpenFolder<'a>> {
    if let Some(view) = loc.view(pkg) {
        run_ok(dev, &root_cmd("mkdir", &["-p", &view]))?;
    }
    let folder = loc.find(dev, pkg)?;
    // A folder that root made through the storage view belongs to root (tried
    // 2026-12-21): it gets the app's uid with the folder's group, as Android sets it up.
    let owner = match owner_of(dev, &folder)? {
        Some((0, g)) => format!("{app_uid}:{g}"),
        Some((u, g)) => format!("{u}:{g}"),
        None => {
            return Err(Error::Phone(format!(
                "{pkg}: {folder} is missing on this phone"
            )));
        }
    };
    run_ok(
        dev,
        &find_replaceable(loc, &folder)
            .args(["-exec", "rm", "-rf", "{}", "+"])
            .root(),
    )?;
    let target = match loc {
        DataFolder::Ce | DataFolder::De => Target::AppFolder,
        DataFolder::Ext | DataFolder::Obb => Target::AppFolderInSharedStorage,
    };
    Ok(OpenFolder {
        loc,
        source,
        sender: Sender::new(dev, &folder, target, source),
        folder,
        owner,
        files: Vec::new(),
    })
}

/// Before Android 11 tar does not notice when a write fails, as with a full disk: the file is
/// cut short, its date is right, and tar ends with 0.
fn check_files(
    dev: &dyn Device,
    folder: &str,
    files: &[(String, u64)],
    source: Source,
) -> Result<()> {
    if dev.info().sdk >= 30 || files.is_empty() {
        return Ok(());
    }
    let find = Cmd::new("find").arg(folder).args(LIST_FILES).root();
    let listing = dev.run(&find)?.check(&find)?;
    let on_phone: HashMap<String, u64> = parse_stat_listing(&listing.exact_text())
        .into_iter()
        .map(|f| (f.path, f.size))
        .collect();
    let doubtful: Vec<(&str, u64)> = files
        .iter()
        .filter(|(path, size)| on_phone.get(&format!("{folder}/{path}")) != Some(size))
        .map(|(path, size)| (path.as_str(), *size))
        .collect();
    let broken = check_sizes(dev, folder, true, &doubtful)?.broken;
    if broken.is_empty() {
        return Ok(());
    }
    let (phone, again) = match source {
        Source::Backup => ("phone", "Restore"),
        Source::OldPhone => ("new phone", "Move"),
    };
    Err(Error::Phone(format!(
        "not all files in {folder} are whole: {}. Is the {phone} full? {again} this app again.",
        name_broken(&broken)
    )))
}

fn finish_location(dev: &dyn Device, t: OpenFolder) -> Result<()> {
    let OpenFolder {
        loc,
        folder,
        owner,
        sender,
        files,
        source,
    } = t;
    sender.finish()?;
    check_files(dev, &folder, &files, source)?;
    run_ok(dev, &root_cmd("chown", &[&owner, &folder]))?;
    run_ok(
        dev,
        &find_replaceable(loc, &folder)
            .args(["-exec", "chown", "-R", owner.as_str(), "{}", "+"])
            .root(),
    )?;
    // -D: without it files under /data/data and /data/user_de lose the app's SELinux
    // categories (tried 2026-12-21); it changes nothing under /data/media.
    run_ok(dev, &root_cmd("restorecon", &["-RFD", &folder]))?;
    Ok(())
}

fn restore_locations(
    dev: &dyn Device,
    pkg: &str,
    app_uid: u32,
    series: SeriesReader,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    force_stop(dev, pkg)?;
    let mut stats = DataStats::default();
    let mut open: Option<OpenFolder> = None;
    send_entries(dev, pkg, app_uid, series, &mut open, &mut stats, progress)?;
    if let Some(last) = open {
        finish_location(dev, last)?;
    }
    force_stop(dev, pkg)?;
    Ok(stats)
}

/// Streams the entries into the phone, one location after the other; the last one stays
/// in `open`.
fn send_entries<'a>(
    dev: &'a dyn Device,
    pkg: &str,
    app_uid: u32,
    series: SeriesReader,
    open: &mut Option<OpenFolder<'a>>,
    stats: &mut DataStats,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    // `read_entries` refused a backup with its locations out of order; this is only a guard.
    let mut done: Vec<DataFolder> = Vec::new();
    for part in series.parts() {
        let mut ar = series.open(part)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            let full = safe_rel_path(&e.path()?.to_string_lossy())?;
            let (loc, rel) = place_of(pkg, &full, series.source())?;
            let in_shared_storage = matches!(loc, DataFolder::Ext | DataFolder::Obb);
            // Kept on the phone, and `lib` is a link out of the app's folder.
            if loc.never_touches(rel.split('/').next().unwrap_or(rel)) {
                stats
                    .warnings
                    .push(format!("skipped {full}: caches and `lib` are not restored"));
                continue;
            }
            if open.as_ref().map(|t| t.loc) != Some(loc) {
                if let Some(t) = open.take() {
                    done.push(t.loc);
                    finish_location(dev, t)?;
                }
                if done.contains(&loc) {
                    return Err(Error::Format(format!(
                        "{pkg}: app data entries are out of order"
                    )));
                }
                *open = Some(start_location(dev, pkg, app_uid, loc, series.source())?);
            }
            let t = open.as_mut().expect("opened above");
            let own = loc.targets_of_links(pkg);
            let source = series.source();
            let Some(kind) = phone_tar::entry_kind(&e, rel, &own, &mut stats.warnings, source)?
            else {
                continue;
            };
            if in_shared_storage && matches!(kind, EntryKind::Symlink { .. }) {
                stats
                    .warnings
                    .push(format!("skipped {full}: shared storage holds no links"));
                continue;
            }
            if let Some(why) = t.sender.accept(rel, &kind) {
                stats.warnings.push(format!("skipped {full}: {why}"));
                continue;
            }
            let size = kind.file_size();
            let meta = EntryMeta {
                path: rel.to_string(),
                mtime: e.header().mtime().unwrap_or(0),
                mode: e.header().mode().unwrap_or(0o600),
                kind,
            };
            t.sender.send(
                &meta,
                &mut CountingReader {
                    inner: &mut e,
                    progress: &mut *progress,
                },
            )?;
            if let Some(size) = size {
                stats.files += 1;
                stats.bytes += size;
                t.files.push((rel.to_string(), size));
            }
        }
    }
    Ok(())
}

const BLOCK: u64 = 4096;

/// The location of an entry of the backup, and its path in there.
fn place_of<'p>(pkg: &str, full: &'p str, source: Source) -> Result<(DataFolder, &'p str)> {
    let (prefix, rel) = full
        .split_once('/')
        .ok_or_else(|| Error::UnsafePath(full.to_string()))?;
    let loc = DataFolder::from_prefix(prefix).ok_or_else(|| {
        Error::Format(match source {
            Source::Backup => format!(
                "{pkg}: the backup holds app data in {prefix}/, which this phonehop does not know (made by a newer one?)"
            ),
            Source::OldPhone => format!(
                "{pkg}: the old phone's app data has a folder {prefix}/, which this phonehop does not know"
            ),
        })
    })?;
    Ok((loc, rel))
}

/// What the backup holds for this app, read before anything on the phone changes: every
/// entry must have its place, one location after the other, or the old data would be gone
/// for nothing. Gives the space the entries take on the phone (whole blocks) and the
/// locations they are in, in their order.
fn read_entries(pkg: &str, series: SeriesReader) -> Result<(u64, Vec<DataFolder>)> {
    let source = series.source();
    let (mut bytes, mut locations) = (0u64, Vec::<DataFolder>::new());
    for part in series.parts() {
        for entry in series.open(part)?.entries()? {
            let e = entry?;
            bytes = bytes.saturating_add(e.size().div_ceil(BLOCK).max(1).saturating_mul(BLOCK));
            let full = safe_rel_path(&e.path()?.to_string_lossy())?;
            let (loc, rel) = place_of(pkg, &full, source)?;
            if loc.never_touches(rel.split('/').next().unwrap_or(rel)) {
                continue;
            }
            if locations.last() != Some(&loc) {
                if locations.contains(&loc) {
                    return Err(Error::Format(format!(
                        "{pkg}: app data entries are out of order"
                    )));
                }
                locations.push(loc);
            }
        }
    }
    Ok((bytes, locations))
}

/// The old data is deleted before the new data arrives, so the new data must fit: into what
/// is free plus what deleting frees (not the caches, not places the backup does not hold).
/// A phone that does not say how much is free is not held up.
fn check_space(dev: &dyn Device, pkg: &str, needed: u64, locations: &[DataFolder]) -> Result<()> {
    let Some(free) = free_space_if_told(dev)? else {
        return Ok(());
    };
    if needed.saturating_add(RESTORE_RESERVE_BYTES) <= free {
        return Ok(());
    }
    let mut freed = 0u64;
    for &loc in locations {
        let folder = loc.find(dev, pkg)?;
        let du = find_replaceable(loc, &folder)
            .args(["-exec", "du", "-s", "-k", "{}", "+"])
            .root();
        let kb = du_sum_below(&dev.run(&du)?.text(), &folder);
        freed = freed.saturating_add(kb.saturating_mul(1024));
    }
    let available = free.saturating_add(freed);
    if needed <= freed || needed.saturating_add(RESTORE_RESERVE_BYTES) <= available {
        return Ok(());
    }
    Err(Error::Phone(format!(
        "not enough free space on the phone for this app's data (need {} MB, have {} MB); it was left as it is",
        needed
            .saturating_add(RESTORE_RESERVE_BYTES)
            .div_ceil(1_048_576),
        available / 1_048_576
    )))
}

/// Replaces the app's data with the backup's. Nothing is changed unless the
/// phone has root and the app is installed. Journaled; the entry is cleared only when
/// every location is done, so a half-replaced app is reported by the next run.
pub fn restore(
    dev: &dyn Device,
    journal: &Journal,
    pkg: &str,
    series: SeriesReader,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    need_root(dev)?;
    series.verify()?;
    let (this_phone, done) = match series.source() {
        Source::Backup => ("this phone", "restored"),
        Source::OldPhone => ("the new phone", "moved"),
    };
    // Read on the computer only, before anything on the phone.
    let (needed, locations) = read_entries(pkg, series)?;
    // That can take minutes, and the phone may have restarted meanwhile. A locked one hides the
    // app's folder.
    if !takes_files(dev, MEDIA_TIMEOUT)? {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let Some((app_uid, _)) = owner_of(dev, &DataFolder::Ce.folder(pkg, dev.info().sdk))? else {
        return Err(Error::Phone(format!(
            "{pkg} is not installed on {this_phone}, so its data was not {done}"
        )));
    };
    if app_uid < FIRST_APP_UID {
        return Err(Error::Phone(format!(
            "{pkg} is part of Android on {this_phone}; its data was left as it is"
        )));
    }
    let serial = dev.info().serial.clone();
    // An entry from an earlier attempt: the old data is gone, nothing is left to protect.
    let cut_before = journal
        .pending(&serial)?
        .iter()
        .any(|e| matches!(&e.change, Change::AppDataRestore { package } if package == pkg));
    if !cut_before {
        check_space(dev, pkg, needed, &locations)?;
    }
    journal.record(
        &serial,
        Change::AppDataRestore {
            package: pkg.to_string(),
        },
    )?;
    let stats = restore_locations(dev, pkg, app_uid, series, progress)?;
    for e in journal.pending(&serial)? {
        if matches!(&e.change, Change::AppDataRestore { package } if package == pkg) {
            journal.clear(e.id)?;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::app_data::backup::backup;
    use crate::category::app_data::tests::{P, backed_up, backup_of, names, rooted, seed, writer};
    use crate::device::cmd::Cmd;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::format::PartInfo;
    use crate::model::phone::RootMode;
    use std::path::Path;

    /// adb before 35.0.1 ends with 0 when it loses the phone, here at any byte of the answer.
    #[test]
    fn half_an_answer_about_the_owner_is_a_lost_phone() {
        let dev = rooted(34);
        seed(&dev);
        let folder = format!("/data/data/{P}");
        let (user, group) = owner_of(&dev, &folder).unwrap().unwrap();
        for bytes in 0..format!("{user} {group}\n").len() {
            dev.cut_next_answer_to("stat -c", bytes, 0);
            let result = owner_of(&dev, &folder);
            let lost = matches!(result, Err(Error::DeviceGone(_)));
            assert!(lost, "{bytes}: {result:?}");
        }
        assert_eq!(owner_of(&dev, &folder).unwrap(), Some((user, group)));
    }

    /// Restores the app's data from `parts` in `root`.
    fn restored(
        target: &FakeDevice,
        journal: &Journal,
        root: &Path,
        parts: &[PartInfo],
    ) -> Result<DataStats> {
        let series = SeriesReader::new(root, parts, None);
        restore(target, journal, P, series, &mut |_| {})
    }

    /// Parts as a hand-made backup could hold them: any path, any link.
    fn hand_made(root: &Path, entries: &[(&str, EntryKind, &[u8])]) -> Vec<PartInfo> {
        let mut w = writer(root, &format!("apps/{P}/data"));
        for (path, kind, data) in entries {
            let meta = EntryMeta {
                path: path.to_string(),
                mtime: 1,
                mode: 0o600,
                kind: kind.clone(),
            };
            w.append(&meta, &mut &data[..]).unwrap();
        }
        w.finish().unwrap()
    }

    #[test]
    fn an_app_is_missing_only_when_the_phone_says_so() {
        let dev = FakeDevice::android(34).with_root(RootMode::Su);
        assert_eq!(owner_of(&dev, "/data/data/com.a.b").unwrap(), None);
        dev.root_ends_after(0);
        let err = owner_of(&dev, "/data/data/com.a.b").unwrap_err();
        assert!(err.to_string().contains("Permission denied"), "{err}");
        // What it says is one line.
        let dev = rooted(34);
        dev.fail_next("stat", 1, "su: not now\nsu: ask again\n");
        let err = owner_of(&dev, "/data/data/com.a.b").unwrap_err();
        assert!(
            err.to_string().ends_with("su: not now su: ask again"),
            "{err}"
        );
    }

    #[test]
    fn restores_with_the_new_uid_and_label_and_keeps_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(35);
        target.install_app(FakeApp::new("org.other.app", 1));
        let uid = target.install_app(FakeApp::new(P, 7)).uid;
        assert_ne!(uid, 10101, "a different uid than on the old phone");
        target.put_file(&format!("/data/data/{P}/files/old.txt"), b"old", 1);
        target.put_file(&format!("/data/data/{P}/cache/keep.tmp"), b"c", 1);
        let journal = Journal::new(tmp.path().join(".state"));
        let st = restored(&target, &journal, tmp.path(), &parts).unwrap();
        assert_eq!(st.files, 5);
        let hello = format!("/data/data/{P}/files/hello.txt");
        assert_eq!(
            target.file(&hello),
            Some((b"hello".to_vec(), 1_600_000_000))
        );
        assert!(!target.exists(&format!("/data/data/{P}/files/old.txt")));
        assert!(target.exists(&format!("/data/data/{P}/cache/keep.tmp")));
        assert_eq!(target.owner(&hello), Some((uid, uid)));
        // restorecon -RFD (change 5c): the app's categories, the same as its folder's.
        assert_eq!(
            target.label(&hello),
            target.label(&format!("/data/data/{P}"))
        );
        assert!(target.label(&hello).unwrap().ends_with(&format!(":c{uid}")));
        let de = format!("/data/user_de/0/{P}/files/de.txt");
        assert!(target.label(&de).unwrap().ends_with(&format!(":c{uid}")));
        // ext/obb (change 5b): mkdir in the view leaves root as the owner; the app's uid
        // with the folder's group goes on the folder itself and everything in it.
        let ext_dir = format!("/data/media/0/Android/data/{P}");
        let ext = format!("{ext_dir}/files/ext.txt");
        assert_eq!(target.file(&ext).map(|f| f.0), Some(b"ext".to_vec()));
        assert_eq!(target.owner(&ext_dir), Some((uid, 1078)));
        assert_eq!(target.owner(&ext), Some((uid, 1078)));
        assert_eq!(
            target.label(&ext).as_deref(),
            Some("u:object_r:media_rw_data_file:s0")
        );
        let obb_dir = format!("/data/media/0/Android/obb/{P}");
        assert_eq!(target.owner(&obb_dir), Some((uid, 1079)));
        assert_eq!(
            target.owner(&format!("{obb_dir}/main.7.obb")),
            Some((uid, 1079))
        );
        let log = target.log();
        for want in [
            format!("mkdir -p /storage/emulated/0/Android/data/{P}"),
            format!("mkdir -p /storage/emulated/0/Android/obb/{P}"),
            format!("restorecon -RFD /data/data/{P}"),
        ] {
            assert!(log.contains(&want), "{want} in {log:?}");
        }
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    /// Android 9 (sdcardfs): obb under /data/media/obb, and the lower folders belong to
    /// media_rw, which stays as it is.
    #[test]
    fn android_9_uses_its_own_obb_folder_and_keeps_the_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let src = rooted(28);
        seed(&src);
        src.put_file(&format!("/data/media/obb/{P}/main.7.obb"), b"obb", 1);
        let (st, parts) = backup_of(&src, tmp.path());
        assert_eq!(st.files, 5);
        assert!(names(tmp.path(), &parts).contains(&"obb/main.7.obb".to_string()));
        let target = rooted(28);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        restored(&target, &journal, tmp.path(), &parts).unwrap();
        let obb = format!("/data/media/obb/{P}/main.7.obb");
        assert_eq!(target.file(&obb).map(|f| f.0), Some(b"obb".to_vec()));
        assert_eq!(target.owner(&obb), Some((1023, 1023)));
    }

    /// See `DataFolder::places`.
    #[test]
    fn android_10_gets_obb_files_where_it_looks_for_them() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        for (old_kernel, place) in [
            (false, "/data/media/0/Android/obb"),
            (true, "/data/media/obb"),
        ] {
            let target = rooted(29);
            if old_kernel {
                target.has_the_kernel_of_android_9();
            }
            target.install_app(FakeApp::new(P, 7));
            let journal = Journal::new(tmp.path().join(".state"));
            restored(&target, &journal, tmp.path(), &parts).unwrap();
            let obb = format!("{place}/{P}/main.7.obb");
            assert_eq!(target.file(&obb).map(|f| f.0), Some(b"obb".to_vec()));
            assert_eq!(target.owner(&obb), Some((1023, 1023)));
        }
    }

    /// A location this phonehop does not know: from a newer phonehop's backup, or (it cannot
    /// happen, but the text must fit) from the old phone in a move.
    #[test]
    fn an_unknown_location_is_named_for_the_backup_or_the_move() {
        let err = |source| place_of(P, "zz/x", source).unwrap_err().to_string();
        let backup = format!(
            "{P}: the backup holds app data in zz/, which this phonehop does not know (made by a newer one?)"
        );
        assert!(
            err(Source::Backup).ends_with(&backup),
            "{}",
            err(Source::Backup)
        );
        let moved = format!(
            "{P}: the old phone's app data has a folder zz/, which this phonehop does not know"
        );
        assert!(
            err(Source::OldPhone).ends_with(&moved),
            "{}",
            err(Source::OldPhone)
        );
    }

    #[test]
    fn an_app_that_is_not_installed_is_reported_and_nothing_is_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            format!("{P} is not installed on this phone, so its data was not restored")
        );
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
        // In a move it names the new phone and the move.
        let series = SeriesReader::new(tmp.path(), &parts, None).read_from(Source::OldPhone);
        let err = restore(&target, &journal, P, series, &mut |_| {});
        let err = err.unwrap_err().to_string();
        assert_eq!(
            err,
            format!("{P} is not installed on the new phone, so its data was not moved")
        );
        let log = target.log();
        assert!(
            log.iter()
                .all(|c| !c.starts_with("mkdir") && !c.starts_with("find")),
            "{log:?}"
        );
    }

    #[test]
    fn a_restore_that_fails_midway_stays_in_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        target.fail_next_restore_exit(2);
        let journal = Journal::new(tmp.path().join(".state"));
        assert!(restored(&target, &journal, tmp.path(), &parts).is_err());
        let pending = journal.pending(&target.info().serial).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(matches!(&pending[0].change, Change::AppDataRestore { package } if package == P));
    }

    #[test]
    fn without_root_nothing_happens() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts)
            .unwrap_err()
            .to_string();
        assert!(err.contains("root"), "{err}");
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
        let mut w = writer(&tmp.path().join("x"), "apps/x.y/data");
        assert!(backup(&target, P, &mut w, &mut |_| {}).is_err());
        w.abort();
        assert!(target.log().is_empty(), "{:?}", target.log());
    }

    /// A hand-made backup, or one from a newer phonehop: what this phonehop cannot restore is
    /// found before the app's data is deleted.
    #[test]
    fn app_data_that_cannot_be_restored_is_refused_before_the_old_data_goes() {
        let file = EntryKind::File { size: 1 };
        let bad: [&[(&str, EntryKind, &[u8])]; 3] = [
            &[
                ("ce/files/a", file.clone(), b"a"),
                ("zz/x", file.clone(), b"x"),
            ],
            &[("ce", EntryKind::Dir, b"")],
            &[
                ("ce/files/a", file.clone(), b"a"),
                ("de/x", file.clone(), b"x"),
                ("ce/files/b", file.clone(), b"b"),
            ],
        ];
        // Caches stay on the phone and do not count: these are in order.
        let tmp = tempfile::tempdir().unwrap();
        let parts = hand_made(
            tmp.path(),
            &[
                ("ce/files/a", file.clone(), b"a"),
                ("de/x", file.clone(), b"x"),
                ("ce/cache/c", file.clone(), b"c"),
            ],
        );
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        let st = restored(&target, &journal, tmp.path(), &parts).unwrap();
        assert_eq!(st.files, 2, "{st:?}");
        for entries in bad {
            let tmp = tempfile::tempdir().unwrap();
            let parts = hand_made(tmp.path(), entries);
            let target = rooted(34);
            target.install_app(FakeApp::new(P, 7));
            let old = format!("/data/data/{P}/files/old.txt");
            target.put_file(&old, b"old", 1);
            let journal = Journal::new(tmp.path().join(".state"));
            let result = restored(&target, &journal, tmp.path(), &parts);
            assert!(result.is_err(), "{entries:?}: {result:?}");
            assert!(target.exists(&old), "{entries:?}");
            assert!(journal.pending(&target.info().serial).unwrap().is_empty());
        }
    }

    /// `lib` stays on the phone as a link into /data/app: root's `tar -x` would follow it.
    #[test]
    fn a_hand_made_backup_never_writes_into_the_folders_left_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let file = EntryKind::File { size: 1 };
        let parts = hand_made(
            tmp.path(),
            &[
                ("ce/lib/evil.so", file.clone(), b"x"),
                ("ce/cache/evil", file.clone(), b"x"),
                (
                    "ce/code_cache",
                    EntryKind::Symlink {
                        target: "files".into(),
                    },
                    b"",
                ),
                ("ce/files/lib/ok.txt", file, b"x"),
            ],
        );
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        let st = restored(&target, &journal, tmp.path(), &parts).unwrap();
        assert!(!target.exists(&format!("/data/data/{P}/lib/evil.so")));
        assert!(!target.exists(&format!("/data/data/{P}/cache/evil")));
        // Still the folder Android made, not the backup's link.
        assert!(
            target
                .run(&Cmd::new("ls").args(["-1a", &format!("/data/data/{P}/code_cache")]))
                .is_ok_and(|o| o.code == 0)
        );
        assert!(target.exists(&format!("/data/data/{P}/files/lib/ok.txt")));
        assert_eq!((st.files, st.warnings.len()), (1, 3), "{:?}", st.warnings);
    }

    /// `up/l/..` looks like `up`, but on a phone it is the folder above the app's.
    #[test]
    fn a_hand_made_backup_never_writes_through_its_own_links() {
        let tmp = tempfile::tempdir().unwrap();
        let link = |t: &str| EntryKind::Symlink { target: t.into() };
        let file = EntryKind::File { size: 1 };
        let parts = hand_made(
            tmp.path(),
            &[
                ("ce/up", EntryKind::Dir, b""),
                ("ce/up/l", link(".."), b""),
                ("ce/x", link("up/l/.."), b""),
                ("ce/up/l/evil", file.clone(), b"x"),
                ("ce/up/l", file.clone(), b"x"),
                ("ce/xy", file, b"x"),
            ],
        );
        for sdk in [28, 34] {
            let target = rooted(sdk);
            target.install_app(FakeApp::new(P, 7));
            let journal = Journal::new(tmp.path().join(".state"));
            let st = restored(&target, &journal, tmp.path(), &parts).unwrap();
            let app = format!("/data/data/{P}");
            assert_eq!(target.link(&format!("{app}/up/l")).as_deref(), Some(".."));
            assert!(!target.exists(&format!("{app}/x")));
            assert!(!target.exists(&format!("{app}/evil")));
            assert!(target.exists(&format!("{app}/xy")));
            assert_eq!((st.files, st.warnings.len()), (1, 3), "{:?}", st.warnings);
        }
    }

    /// The write fails with a broken pipe first; what adb says afterwards tells that the
    /// phone is gone, so the engine waits for it and tries again.
    #[test]
    fn a_pulled_cable_is_reported_as_a_lost_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        target.cut_next_restore_after(600);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err}");
        restored(&target, &journal, tmp.path(), &parts).unwrap();
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    /// tar's own message (like "No space left on device"), not "broken pipe".
    #[test]
    fn a_tar_that_gives_up_midway_is_quoted() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        target.end_next_restore_after(600, 1);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts)
            .unwrap_err()
            .to_string();
        assert!(err.contains("tar: write error"), "{err}");
    }

    #[test]
    fn a_full_phone_keeps_the_apps_old_data() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        let old = format!("/data/data/{P}/files/old.txt");
        target.put_file(&old, b"old", 1);
        target.set_free_kb(1);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not enough free space"), "{err}");
        assert!(target.exists(&old));
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    /// What stays on the phone (caches, places the backup does not hold) frees nothing.
    #[test]
    fn space_that_is_not_freed_does_not_count() {
        for kept in [
            format!("/data/data/{P}/cache/big"),
            format!("/data/media/0/Android/obb/{P}/main.obb"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let big = vec![1u8; 500_000];
            let parts = hand_made(
                tmp.path(),
                &[("ce/files/new", EntryKind::File { size: 500_000 }, &big)],
            );
            let target = rooted(34);
            target.install_app(FakeApp::new(P, 7));
            let old = format!("/data/data/{P}/files/old.txt");
            target.put_file(&old, b"old", 1);
            target.put_file(&kept, &vec![1u8; 200_000_000], 1);
            target.set_free_kb(1);
            let journal = Journal::new(tmp.path().join(".state"));
            let r = restored(&target, &journal, tmp.path(), &parts);
            assert!(r.is_err(), "{kept}");
            assert!(target.exists(&old), "{kept}");
        }
    }

    /// New data that takes no more room than the old always fits, and a second attempt is
    /// never held up: the old data is gone by then.
    #[test]
    fn a_restore_that_fits_is_not_held_up() {
        let tmp = tempfile::tempdir().unwrap();
        let big = vec![1u8; 500_000];
        let parts = hand_made(
            tmp.path(),
            &[("ce/files/a", EntryKind::File { size: 500_000 }, &big)],
        );
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        target.put_file(&format!("/data/data/{P}/files/a"), &vec![2u8; 600_000], 1);
        target.set_free_kb(1);
        let journal = Journal::new(tmp.path().join(".state"));
        target.cut_next_restore_after(1000);
        let first = restored(&target, &journal, tmp.path(), &parts);
        assert!(matches!(first, Err(Error::DeviceGone(_))), "{first:?}");
        restored(&target, &journal, tmp.path(), &parts).unwrap();
    }

    /// See `DataFolder::places`: the old obb file is in the one or the other.
    #[test]
    fn an_obb_file_that_is_replaced_makes_room_on_android_10() {
        let tmp = tempfile::tempdir().unwrap();
        let big = vec![1u8; 500_000];
        let parts = hand_made(
            tmp.path(),
            &[("obb/main.7.obb", EntryKind::File { size: 500_000 }, &big)],
        );
        for (old_kernel, place) in [
            (false, "/data/media/0/Android/obb"),
            (true, "/data/media/obb"),
        ] {
            let target = rooted(29);
            if old_kernel {
                target.has_the_kernel_of_android_9();
            }
            target.install_app(FakeApp::new(P, 7));
            let obb = format!("{place}/{P}/main.7.obb");
            target.put_file(&obb, &vec![2u8; 600_000], 1);
            target.set_free_kb(1);
            let journal = Journal::new(tmp.path().join(".state"));
            restored(&target, &journal, tmp.path(), &parts).unwrap();
            assert_eq!(target.file(&obb).map(|f| f.0), Some(big.clone()), "{place}");
        }
    }

    /// The app has a `cache` folder, and in shared storage `Cache` is the same name. From
    /// Android 11 on tar cannot replace the folder, and leaves the file's data unread. In it
    /// is a hard link to another app's file, which tar does not refuse.
    #[test]
    fn a_hand_made_backup_cannot_reach_another_app_through_the_cache_folder() {
        const BANK: &str = "/data/data/com.bank/files/secret";
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Link);
        h.set_size(0);
        b.append_link(&mut h, "stolen", format!("../../../../../..{BANK}"))
            .unwrap();
        let hidden = b.into_inner().unwrap();
        for sdk in [28, 30, 31, 34] {
            for pad in [0, 12] {
                let mut data = [vec![b'x'; pad], hidden.clone()].concat();
                data.resize(4 * 512 - pad, 0);
                let size = data.len() as u64;
                let tmp = tempfile::tempdir().unwrap();
                let parts = hand_made(
                    tmp.path(),
                    &[
                        ("ext/a", EntryKind::File { size: 1 }, b"a"),
                        ("ext/Cache", EntryKind::File { size }, &data),
                    ],
                );
                let target = rooted(sdk);
                target.install_app(FakeApp::new(P, 7));
                target.put_file(BANK, b"secret", 1);
                let ext = format!("/data/media/0/Android/data/{P}");
                target.put_file(&format!("{ext}/cache/t.tmp"), b"t", 1);
                let journal = Journal::new(tmp.path().join(".state"));
                let stats = restored(&target, &journal, tmp.path(), &parts).unwrap();
                assert_eq!((stats.files, stats.warnings.len()), (1, 1), "{stats:?}");
                assert!(!target.exists(&format!("{ext}/stolen")), "{sdk} {pad}");
                assert!(target.exists(&format!("{ext}/cache/t.tmp")), "{sdk} {pad}");
            }
        }
    }

    /// Two names in GBK, and one that is too long once every byte of it is a �.
    #[test]
    fn files_whose_names_are_no_text_all_come_back_under_the_names_in_the_warnings() {
        for sdk in [28, 34] {
            let old = rooted(sdk);
            old.install_app(FakeApp::new(P, 7));
            let long = [0xd6; 90];
            let names: [&[u8]; 3] = [b"\xd6\xd0\xce\xc4", b"\xca\xfd\xbe\xdd", &long];
            for (i, name) in names.iter().enumerate() {
                let path = format!("/data/data/{P}/files/{i}");
                old.put_file(&path, format!("file {i}").as_bytes(), 1);
                old.name_is_no_text(&path, name);
            }
            // Two folders, each with a file of the same name.
            for (folder, name) in [("x", b"\xe4"), ("y", b"\xf6")] {
                let path = format!("/data/data/{P}/files/{folder}");
                old.put_file(&format!("{path}/same.txt"), folder.as_bytes(), 1);
                old.name_is_no_text(&path, name);
            }
            let tmp = tempfile::tempdir().unwrap();
            let (stats, parts) = backup_of(&old, tmp.path());
            assert_eq!(stats.warnings.len(), 5, "{stats:?}");

            let new = rooted(sdk);
            new.install_app(FakeApp::new(P, 7));
            let journal = Journal::new(tmp.path().join(".state"));
            let came_back = restored(&new, &journal, tmp.path(), &parts).unwrap();
            assert!(came_back.warnings.is_empty(), "{came_back:?}");
            let contents = ["file 0", "file 1", "file 2", "x", "y"];
            for (i, (warning, content)) in stats.warnings.iter().zip(contents).enumerate() {
                let (_, path) = warning.split_once("write it as ce/").unwrap();
                let below = if i < names.len() { "" } else { "/same.txt" };
                let file = new.file(&format!("/data/data/{P}/{path}{below}"));
                assert_eq!(file.unwrap().0, content.as_bytes(), "{sdk}: {warning}");
            }
        }
    }

    /// Two names that are no valid text become one in the backup. By the time the second one
    /// comes, the app's old data is gone: this must not end the restore.
    #[test]
    fn a_name_that_comes_twice_does_not_end_the_restore() {
        let (one, dir) = (EntryKind::File { size: 1 }, EntryKind::Dir);
        for sdk in [28, 30, 34] {
            let tmp = tempfile::tempdir().unwrap();
            let parts = hand_made(
                tmp.path(),
                &[
                    ("ce/files/\u{fffd}", one.clone(), b"1"),
                    ("ce/files/\u{fffd}", one.clone(), b"2"),
                    ("ce/files/\u{fffd}", dir.clone(), b""),
                    ("ce/files/\u{fffd}/x", one.clone(), b"3"),
                    ("ce/files/d/x", one.clone(), b"4"),
                    ("ce/files/d", one.clone(), b"5"),
                    ("ce/files/z", one.clone(), b"6"),
                ],
            );
            let target = rooted(sdk);
            target.install_app(FakeApp::new(P, 7));
            let journal = Journal::new(tmp.path().join(".state"));
            let stats = restored(&target, &journal, tmp.path(), &parts).unwrap();
            assert_eq!((stats.files, stats.warnings.len()), (3, 4), "{stats:#?}");
            for w in &stats.warnings[..3] {
                assert!(w.starts_with("skipped ce/files/\u{fffd}"), "{w}");
            }
            let folder = DataFolder::Ce.folder(P, sdk);
            for (name, data) in [("\u{fffd}", b"1"), ("d/x", b"4"), ("z", b"6")] {
                let there = target.file(&format!("{folder}/files/{name}"));
                assert_eq!(there.unwrap().0, data, "{sdk} {name}");
            }
            assert!(journal.pending("FAKE01").unwrap().is_empty());
        }
    }

    /// `Cache` is `cache` in shared storage: no backup holds it, and no restore touches it.
    /// `Lib` has nothing to do with the link `lib` next to the app's data.
    #[test]
    fn only_caches_stay_out_of_an_apps_shared_storage() {
        for sdk in [28, 30, 34] {
            let phone = rooted(sdk);
            phone.install_app(FakeApp::new(P, 7));
            let ext = DataFolder::Ext.folder(P, sdk);
            for name in ["Cache/a", "CODE_CACHE/a", "Lib/a", "files/a"] {
                phone.put_file(&format!("{ext}/{name}"), b"old", 1);
            }
            let ce = DataFolder::Ce.folder(P, sdk);
            phone.put_file(&format!("{ce}/Cache/a"), b"old", 1);
            let tmp = tempfile::tempdir().unwrap();
            let (_, parts) = backup_of(&phone, tmp.path());
            let in_backup = names(tmp.path(), &parts);
            assert!(
                !in_backup.iter().any(|n| n.starts_with("ext/C")),
                "{in_backup:?}"
            );
            for name in ["Cache/a", "Lib/a", "files/a"] {
                phone.put_file(&format!("{ext}/{name}"), b"new", 2);
            }
            let journal = Journal::new(tmp.path().join(".state"));
            let stats = restored(&phone, &journal, tmp.path(), &parts).unwrap();
            assert!(stats.warnings.is_empty(), "{stats:?}");
            let now = |path: String| phone.file(&path).map(|(data, _)| data);
            assert_eq!(now(format!("{ext}/Cache/a")).unwrap(), b"new", "{sdk}");
            assert_eq!(now(format!("{ext}/Lib/a")).unwrap(), b"old", "{sdk}");
            assert_eq!(now(format!("{ext}/files/a")).unwrap(), b"old", "{sdk}");
            assert_eq!(now(format!("{ce}/Cache/a")).unwrap(), b"old", "{sdk}");
        }
    }

    /// Before Android 11 tar does not notice a full disk: the file is cut short, its date is
    /// right, and all seems well.
    #[test]
    fn app_data_that_is_not_whole_is_an_error_on_android_9_and_10() {
        for (sdk, name) in [
            (28, "ce/files/a"),
            (29, "ce/files/a\nb"),
            (29, "ext/files/a"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let kind = EntryKind::File { size: 3 };
            let parts = hand_made(
                tmp.path(),
                &[(name, kind.clone(), b"abc"), ("ext/z", kind, b"abc")],
            );
            let journal = Journal::new(tmp.path().join(".state"));
            let (loc, rel) = name.split_once('/').unwrap();
            let folder = DataFolder::from_prefix(loc).unwrap().folder(P, sdk);
            let target = rooted(sdk);
            target.install_app(FakeApp::new(P, 7));
            target.empty_after_restore(&format!("{folder}/{rel}"));
            let error = restored(&target, &journal, tmp.path(), &parts)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(rel) && error.contains("0 of 3 bytes"),
                "{error}"
            );
            let stats = restored(&target, &journal, tmp.path(), &parts).unwrap();
            assert_eq!((stats.files, stats.warnings.len()), (2, 0), "{stats:?}");
        }
    }

    /// Termux, for example, is full of them.
    #[test]
    fn links_to_the_apps_own_folders_come_back() {
        let links = [
            (
                "/data/data/{P}/files/usr/bin/sh",
                "/data/data/{P}/files/usr/bin/dash",
            ),
            ("/data/data/{P}/files/user", "/data/user/0/{P}/files/usr"),
            ("/data/user_de/0/{P}/files/ce", "/data/data/{P}/files"),
            ("/data/data/{P}/files/usr/rel", "../usr/bin"),
        ]
        .map(|(l, t)| (l.replace("{P}", P), t.replace("{P}", P)));
        let refused = [
            ("/data/data/{P}/files/other", "/data/data/com.other/files"),
            ("/data/data/{P}/files/up", "usr/../../../com.other"),
        ]
        .map(|(l, t)| (l.replace("{P}", P), t.to_string()));
        for sdk in [28, 34] {
            let src = rooted(sdk);
            seed(&src);
            src.put_file(&format!("/data/data/{P}/files/usr/bin/dash"), b"#", 1);
            for (link, target) in links.iter().chain(&refused) {
                src.put_link(link, target);
            }
            let tmp = tempfile::tempdir().unwrap();
            let (stats, parts) = backup_of(&src, tmp.path());
            assert_eq!(stats.warnings.len(), 2, "{stats:?}");
            for (i, (link, _)) in refused.iter().enumerate() {
                let rel = link.rsplit_once(P).unwrap().1.trim_start_matches('/');
                assert!(stats.warnings[i].contains(rel), "{stats:?}");
            }
            let dst = rooted(sdk);
            seed(&dst);
            let journal = Journal::new(tmp.path().join(".state"));
            let stats = restored(&dst, &journal, tmp.path(), &parts).unwrap();
            assert_eq!(stats.warnings, Vec::<String>::new());
            for (link, target) in &links {
                assert_eq!(dst.link(link).as_ref(), Some(target), "{sdk} {link}");
            }
        }
    }

    /// Shared storage holds no links, and it folds names in ways we cannot copy exactly.
    #[test]
    fn links_never_go_into_shared_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let link = EntryKind::Symlink { target: ".".into() };
        let file = EntryKind::File { size: 1 };
        let parts = hand_made(
            tmp.path(),
            &[
                ("ext/\u{df}", link.clone(), b""),
                ("ext/ss/a", file.clone(), b"x"),
                ("obb/l", link, b""),
                ("obb/main.obb", file, b"x"),
            ],
        );
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        let st = restored(&target, &journal, tmp.path(), &parts).unwrap();
        assert!(!target.exists(&format!("/data/media/0/Android/data/{P}/\u{df}")));
        assert!(!target.exists(&format!("/data/media/0/Android/obb/{P}/l")));
        assert_eq!((st.files, st.warnings.len()), (2, 2), "{:?}", st.warnings);
    }

    /// Android's own parts (settings, SMS database) run under uids below 10000.
    #[test]
    fn a_hand_made_backup_cannot_replace_androids_own_data() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        let mut app = FakeApp::new(P, 7);
        app.uid = 1001;
        app.system = true;
        target.install_app(app);
        let old = format!("/data/data/{P}/databases/mmssms.db");
        target.put_file(&old, b"sms", 1);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts)
            .unwrap_err()
            .to_string();
        assert!(err.contains("part of Android"), "{err}");
        assert!(target.exists(&old));
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }
    #[test]
    fn a_restore_the_phone_does_not_confirm_is_a_lost_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        target.lose_next_restore_after(0);
        let journal = Journal::new(tmp.path().join(".state"));
        let r = restored(&target, &journal, tmp.path(), &parts);
        assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
    }

    /// Android 9 and 10 write such an entry wherever root may write.
    #[test]
    fn a_hand_made_backup_cannot_pass_a_files_data_off_as_entries() {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        let name = b"../../local/tmp/x/evil";
        h.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name);
        h.set_size(4);
        h.set_mode(0o600);
        h.set_cksum();
        b.append(&h, &b"evil"[..]).unwrap();
        let inside = b.into_inner().unwrap();
        let file = |d: &[u8]| EntryKind::File {
            size: d.len() as u64,
        };
        for sdk in [28, 29, 30, 34] {
            for (first, second) in [("ce/f", "ce/f/x/y"), ("ext/F", "ext/f/x/y")] {
                let tmp = tempfile::tempdir().unwrap();
                let parts = hand_made(
                    tmp.path(),
                    &[(first, file(b"1"), b"1"), (second, file(&inside), &inside)],
                );
                let target = rooted(sdk);
                target.install_app(FakeApp::new(P, 7));
                let journal = Journal::new(tmp.path().join(".state"));
                let r = restored(&target, &journal, tmp.path(), &parts);
                let refused = matches!(&r, Err(Error::Format(_)));
                let left_out = matches!(&r, Ok(st) if st.files == 1 && st.warnings.len() == 1);
                assert!(refused || left_out, "{sdk} {second}: {r:?}");
                let evil: Vec<String> = target.log();
                assert!(!target.exists("/data/local/tmp/x/evil"), "{sdk} {evil:?}");
            }
        }
    }
}
