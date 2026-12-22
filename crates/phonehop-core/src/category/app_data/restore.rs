//! Replaces an app's data with the backup's.

use std::collections::BTreeSet;
use std::io::Write;

use crate::category::app_data::{
    DataFolder, DataStats, NEVER_TOUCHED, find_replaceable, force_stop, need_root,
};
use crate::category::phone_tar;
use crate::counting_reader::CountingReader;
use crate::device::parse::parse_du_k;
use crate::device::root_shell::{root_cmd, run_ok};
use crate::device::storage::{RESTORE_RESERVE_BYTES, free_space_if_told};
use crate::device::{CmdOutput, Device, SinkStream};
use crate::format::part_reader::SeriesReader;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta, append_entry};
use crate::journal::{Change, Journal};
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
    let mut it = text.split_whitespace().map(str::parse::<u32>);
    match (st.code, it.next(), it.next(), it.next()) {
        (0, Some(Ok(u)), Some(Ok(g)), None) => Ok(Some((u, g))),
        (0, None, ..) => Err(Error::DeviceGone(dev.info().serial.clone())), // a lost answer
        _ => Err(Error::Phone(format!(
            "the owner of {path} could not be read: {}{}",
            text.trim(),
            st.stderr.trim()
        ))),
    }
}

/// Takes a stream's place in a `tar::Builder` once the stream itself is finished.
struct ClosedStream;

impl Write for ClosedStream {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for ClosedStream {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        Err(Error::Format("the stream is closed".into()))
    }
}

struct OpenFolder {
    loc: DataFolder,
    folder: String,
    owner: String,
    tar: tar::Builder<Box<dyn SinkStream>>,
    /// Links this restore sent: root's tar would follow them, so nothing goes below one.
    links: BTreeSet<String>,
}

impl OpenFolder {
    /// `rel` is one of the links sent before, or lies below one.
    fn through_link(&self, rel: &str) -> bool {
        let mut p = rel;
        loop {
            if self.links.contains(p) {
                return true;
            }
            match p.rsplit_once('/') {
                Some((up, _)) => p = up,
                None => return false,
            }
        }
    }

    /// Ends the stream, also after an entry could not be sent.
    fn close(&mut self, sent: Result<()>) -> Result<()> {
        let sent = sent.and_then(|()| Ok(self.tar.finish()?));
        let sink = std::mem::replace(self.tar.get_mut(), Box::new(ClosedStream));
        phone_tar::end_extract(sent, sink, format!("tar -x -f - -C {}", self.folder))
    }
}

fn start_location(
    dev: &dyn Device,
    pkg: &str,
    app_uid: u32,
    loc: DataFolder,
) -> Result<OpenFolder> {
    if let Some(view) = loc.view(pkg) {
        run_ok(dev, &root_cmd("mkdir", &["-p", &view]))?;
    }
    let folder = loc.find(dev, pkg)?;
    // A folder that root made through the storage view belongs to root (spike 2026-12-21,
    // change 5b): it gets the app's uid with the folder's group, as Android sets it up.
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
        &find_replaceable(&folder)
            .args(["-exec", "rm", "-rf", "{}", "+"])
            .root(),
    )?;
    let sink = dev.write_stream(&root_cmd("tar", &["-x", "-f", "-", "-C", &folder]))?;
    Ok(OpenFolder {
        loc,
        folder,
        owner,
        tar: tar::Builder::new(sink),
        links: BTreeSet::new(),
    })
}

fn finish_location(dev: &dyn Device, mut t: OpenFolder) -> Result<()> {
    t.close(Ok(()))?;
    let OpenFolder { folder, owner, .. } = t;
    run_ok(dev, &root_cmd("chown", &[&owner, &folder]))?;
    run_ok(
        dev,
        &find_replaceable(&folder)
            .args(["-exec", "chown", "-R", owner.as_str(), "{}", "+"])
            .root(),
    )?;
    // -D: without it files under /data/data and /data/user_de lose the app's SELinux
    // categories (spike 2026-12-21, change 5c); it changes nothing under /data/media.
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
    let sent = send_entries(dev, pkg, app_uid, series, &mut open, &mut stats, progress);
    match (sent, open.take()) {
        (Ok(()), Some(t)) => finish_location(dev, t)?,
        (Err(e), Some(mut t)) => t.close(Err(e))?,
        (sent, None) => sent?,
    }
    force_stop(dev, pkg)?;
    Ok(stats)
}

/// Streams the entries into the phone, one location after the other; the last one stays
/// in `open`, also when an entry fails.
fn send_entries(
    dev: &dyn Device,
    pkg: &str,
    app_uid: u32,
    series: SeriesReader,
    open: &mut Option<OpenFolder>,
    stats: &mut DataStats,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let mut done: Vec<DataFolder> = Vec::new();
    for part in series.parts() {
        let mut ar = series.open(part)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            let full = safe_rel_path(&e.path()?.to_string_lossy())?;
            let (prefix, rel) = full
                .split_once('/')
                .ok_or_else(|| Error::UnsafePath(full.clone()))?;
            let loc =
                DataFolder::from_prefix(prefix).ok_or_else(|| Error::UnsafePath(full.clone()))?;
            // Kept on the phone, and `lib` is a link out of the app's folder. No backup of
            // ours holds them.
            if NEVER_TOUCHED.contains(&rel.split('/').next().unwrap_or(rel)) {
                stats
                    .warnings
                    .push(format!("skipped {full}: not part of a backup"));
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
                *open = Some(start_location(dev, pkg, app_uid, loc)?);
            }
            let t = open.as_mut().expect("opened above");
            if t.through_link(rel) {
                stats
                    .warnings
                    .push(format!("skipped {full}: it would go through a link"));
                continue;
            }
            let Some(kind) = phone_tar::entry_kind(&e, rel, &mut stats.warnings)? else {
                continue;
            };
            if matches!(kind, EntryKind::Symlink { .. }) {
                // Shared storage holds none, and it folds names (case, accents) in ways
                // `through_link` could not follow.
                if matches!(loc, DataFolder::Ext | DataFolder::Obb) {
                    stats
                        .warnings
                        .push(format!("skipped {full}: shared storage holds no links"));
                    continue;
                }
                t.links.insert(rel.to_string());
            }
            let size = kind.file_size();
            let meta = EntryMeta {
                path: rel.to_string(),
                mtime: e.header().mtime().unwrap_or(0),
                mode: e.header().mode().unwrap_or(0o600),
                kind,
            };
            append_entry(
                &mut t.tar,
                &meta,
                &mut CountingReader {
                    inner: &mut e,
                    progress: &mut *progress,
                },
            )?;
            if let Some(size) = size {
                stats.files += 1;
                stats.bytes += size;
            }
        }
    }
    Ok(())
}

const BLOCK: u64 = 4096;

/// Space the backup's entries take on the phone (whole blocks) and the locations they are in.
fn wanted_space(series: SeriesReader) -> Result<(u64, Vec<DataFolder>)> {
    let (mut bytes, mut locations) = (0u64, Vec::new());
    for part in series.parts() {
        for entry in series.open(part)?.entries()? {
            let e = entry?;
            bytes = bytes.saturating_add(e.size().div_ceil(BLOCK).max(1).saturating_mul(BLOCK));
            let path = e.path()?;
            let prefix = path.components().next().map(|c| c.as_os_str());
            if let Some(l) = prefix
                .and_then(|p| p.to_str())
                .and_then(DataFolder::from_prefix)
                .filter(|l| !locations.contains(l))
            {
                locations.push(l);
            }
        }
    }
    Ok((bytes, locations))
}

/// The old data is deleted before the new data arrives, so the new data must fit: into what
/// is free plus what deleting frees (not the caches, not places the backup does not hold).
/// A phone that does not say how much is free is not held up.
fn check_space(dev: &dyn Device, pkg: &str, series: SeriesReader) -> Result<()> {
    let Some(free) = free_space_if_told(dev)? else {
        return Ok(());
    };
    let at_most = series.parts().iter().fold(RESTORE_RESERVE_BYTES, |n, p| {
        n.saturating_add(p.uncompressed_bytes)
            .saturating_add(p.entries.saturating_mul(BLOCK))
    });
    if at_most <= free {
        return Ok(()); // nearly always: no need to read the parts twice
    }
    let (needed, locations) = wanted_space(series)?;
    let mut freed = 0u64;
    for loc in locations {
        let du = find_replaceable(&loc.find(dev, pkg)?)
            .args(["-exec", "du", "-s", "-k", "{}", "+"])
            .root();
        for (_, kb) in parse_du_k(&dev.run(&du)?.text()) {
            freed = freed.saturating_add(kb.saturating_mul(1024));
        }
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

/// Replaces the app's data with the backup's (spec §8.6). Nothing is changed unless the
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
    let Some((app_uid, _)) = owner_of(dev, &DataFolder::Ce.folder(pkg, dev.info().sdk))? else {
        return Err(Error::Phone(format!(
            "{pkg} is not installed on this phone, so its data was not restored"
        )));
    };
    if app_uid < FIRST_APP_UID {
        return Err(Error::Phone(format!(
            "{pkg} is part of Android on this phone; its data was left as it is"
        )));
    }
    let serial = dev.info().serial.clone();
    // An entry from an earlier attempt: the old data is gone, nothing is left to protect.
    let cut_before = journal
        .pending(&serial)?
        .iter()
        .any(|e| matches!(&e.change, Change::AppDataRestore { package } if package == pkg));
    if !cut_before {
        check_space(dev, pkg, series)?;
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

    #[test]
    fn an_app_that_is_not_installed_is_reported_and_nothing_is_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restored(&target, &journal, tmp.path(), &parts)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not installed"), "{err}");
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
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

    /// Each link alone stays inside, but `up/l/..` is the folder above the app's on a phone.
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
                ("ce/x/org.other.app/evil", file.clone(), b"x"),
                ("ce/x", file.clone(), b"x"),
                ("ce/xy", file, b"x"),
            ],
        );
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        let st = restored(&target, &journal, tmp.path(), &parts).unwrap();
        assert!(!target.exists(&format!("/data/data/{P}/x/org.other.app/evil")));
        assert_eq!(target.file(&format!("/data/data/{P}/x")), None);
        assert!(target.exists(&format!("/data/data/{P}/xy")));
        assert_eq!((st.files, st.warnings.len()), (1, 2), "{:?}", st.warnings);
    }

    /// The write fails with a broken pipe first; what adb says afterwards tells that the
    /// phone is gone, so the engine waits for it and tries again (spec §10).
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
}
