//! App data (spec §8.6), root on both phones: an app's four folders, without caches.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use crate::category::media::Counting;
use crate::cmd::Cmd;
use crate::device::parse::{parse_du_k, parse_ls};
use crate::device::{Device, STORAGE_ROOT, SinkStream};
use crate::format::part::{
    EntryKind, EntryMeta, PartSeriesWriter, append_entry, open_part, verify_checksum,
};
use crate::format::safety::{check_link_target, safe_rel_path};
use crate::format::{PartInfo, Password};
use crate::journal::{Change, Journal};
use crate::{Error, Result};

/// Never backed up, never replaced: caches, and the link to the app's native code.
pub const KEEP: [&str; 3] = ["cache", "code_cache", "lib"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    Ce,
    De,
    Ext,
    Obb,
}

impl Location {
    pub const ALL: [Location; 4] = [Location::Ce, Location::De, Location::Ext, Location::Obb];

    pub fn prefix(self) -> &'static str {
        match self {
            Location::Ce => "ce",
            Location::De => "de",
            Location::Ext => "ext",
            Location::Obb => "obb",
        }
    }

    pub fn from_prefix(s: &str) -> Option<Location> {
        Location::ALL.into_iter().find(|l| l.prefix() == s)
    }

    /// The real folder (for ext/obb the one under /data/media, never the storage view).
    /// obb moved into the user's folder with Android 11 (spike 2026-12-21: API 37 uses
    /// /data/media/0/Android/obb; /data/media/obb is the sdcardfs place, API ≤ 29).
    pub fn folder(self, pkg: &str, sdk: u32) -> String {
        match self {
            Location::Ce => format!("/data/data/{pkg}"),
            Location::De => format!("/data/user_de/0/{pkg}"),
            Location::Ext => format!("/data/media/0/Android/data/{pkg}"),
            Location::Obb if sdk <= 29 => format!("/data/media/obb/{pkg}"),
            Location::Obb => format!("/data/media/0/Android/obb/{pkg}"),
        }
    }

    /// The storage view of ext/obb: creating the folder there lets Android set it up.
    pub fn view(self, pkg: &str) -> Option<String> {
        match self {
            Location::Ext => Some(format!("{STORAGE_ROOT}/Android/data/{pkg}")),
            Location::Obb => Some(format!("{STORAGE_ROOT}/Android/obb/{pkg}")),
            Location::Ce | Location::De => None,
        }
    }
}

fn root_cmd(program: &str, args: &[&str]) -> Cmd {
    Cmd::new(program).args(args.iter().copied()).root()
}

fn run_ok(dev: &dyn Device, cmd: &Cmd) -> Result<String> {
    Ok(dev.run(cmd)?.check(cmd)?.text())
}

fn need_root(dev: &dyn Device) -> Result<()> {
    if dev.info().rooted() {
        Ok(())
    } else {
        Err(Error::Phone(
            "app data needs root on this phone; it was left as it is".into(),
        ))
    }
}

/// `find <folder> -mindepth 1 -maxdepth 1 ! -name cache ! -name code_cache ! -name lib`
fn outside_keep(folder: &str) -> Cmd {
    Cmd::new("find").args([
        folder,
        "-mindepth",
        "1",
        "-maxdepth",
        "1",
        "!",
        "-name",
        "cache",
        "!",
        "-name",
        "code_cache",
        "!",
        "-name",
        "lib",
    ])
}

/// Bytes of app data per package (root `du`, 50 packages per call); missing folders are 0.
pub fn data_sizes(dev: &dyn Device, packages: &[String]) -> Result<BTreeMap<String, u64>> {
    let sdk = dev.info().sdk;
    let mut sizes = BTreeMap::new();
    for chunk in packages.chunks(50) {
        let paths: Vec<String> = chunk
            .iter()
            .flat_map(|p| Location::ALL.map(|l| l.folder(p, sdk)))
            .collect();
        let cmd = Cmd::new("du").args(["-s", "-k"]).args(paths).root();
        // du exits non-zero for a folder that does not exist and still prints the others.
        for (path, kb) in parse_du_k(&dev.run(&cmd)?.text()) {
            if let Some(pkg) = chunk
                .iter()
                .find(|p| Location::ALL.iter().any(|l| l.folder(p, sdk) == path))
            {
                *sizes.entry(pkg.clone()).or_insert(0) += kb * 1024;
            }
        }
    }
    Ok(sizes)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DataStats {
    pub files: u64,
    pub bytes: u64,
    pub warnings: Vec<String>,
}

fn force_stop(dev: &dyn Device, pkg: &str) -> Result<()> {
    run_ok(dev, &root_cmd("am", &["force-stop", pkg])).map(|_| ())
}

/// An entry's kind for app data: folders, files, links that stay inside; else None + warning.
fn entry_kind<R: Read>(
    e: &tar::Entry<'_, R>,
    rel: &str,
    warnings: &mut Vec<String>,
) -> Result<Option<EntryKind>> {
    Ok(match e.header().entry_type() {
        tar::EntryType::Directory => Some(EntryKind::Dir),
        tar::EntryType::Regular | tar::EntryType::Continuous => {
            Some(EntryKind::File { size: e.size() })
        }
        tar::EntryType::Symlink => {
            let target = e
                .link_name()?
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if check_link_target(rel, &target).is_err() {
                warnings.push(format!("skipped link pointing outside: {rel} -> {target}"));
                None
            } else {
                Some(EntryKind::Symlink { target })
            }
        }
        other => {
            warnings.push(format!("skipped special file {rel} ({other:?})"));
            None
        }
    })
}

fn copy_location<R: Read>(
    src: R,
    loc: Location,
    writer: &mut PartSeriesWriter,
    stats: &mut DataStats,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let mut ar = tar::Archive::new(src);
    for entry in ar.entries()? {
        let mut e = entry?;
        let raw = e.path()?.to_string_lossy().to_string();
        let Ok(rel) = safe_rel_path(&raw) else {
            stats.warnings.push(format!("skipped unsafe path {raw}"));
            continue;
        };
        let Some(kind) = entry_kind(&e, &rel, &mut stats.warnings)? else {
            continue;
        };
        let size = match kind {
            EntryKind::File { size } => Some(size),
            _ => None,
        };
        let meta = EntryMeta {
            path: format!("{}/{rel}", loc.prefix()),
            mtime: e.header().mtime().unwrap_or(0),
            mode: e.header().mode().unwrap_or(0o600),
            kind,
        };
        writer.append(
            &meta,
            &mut Counting {
                inner: &mut e,
                progress: &mut *progress,
            },
        )?;
        if let Some(size) = size {
            stats.files += 1;
            stats.bytes += size;
        }
    }
    Ok(())
}

/// The app is force-stopped, then each existing location is read with one root `tar -c`.
pub fn backup_data(
    dev: &dyn Device,
    pkg: &str,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    need_root(dev)?;
    force_stop(dev, pkg)?;
    let sdk = dev.info().sdk;
    let mut stats = DataStats::default();
    for loc in Location::ALL {
        let folder = loc.folder(pkg, sdk);
        let ls = dev.run(&root_cmd("ls", &["-1a", &folder]))?;
        if ls.code != 0 {
            continue; // this app has no such folder
        }
        let names: Vec<String> = parse_ls(&ls.text())
            .into_iter()
            .filter(|n| !KEEP.contains(&n.as_str()))
            .map(|n| format!("./{n}"))
            .collect();
        if names.is_empty() {
            continue;
        }
        let cmd = Cmd::new("tar")
            .args(["-c", "-f", "-", "-C", folder.as_str()])
            .args(names)
            .root();
        let mut stream = dev.read_stream(&cmd)?;
        let copied = copy_location(&mut *stream, loc, writer, &mut stats, progress);
        let finished = stream.finish();
        match (copied, finished) {
            (_, Err(e @ Error::DeviceGone(_))) => return Err(e),
            (Err(e), _) | (Ok(()), Err(e)) => return Err(e),
            (Ok(()), Ok(out)) if out.code != 0 => stats.warnings.push(format!(
                "some {} files could not be read (tar exit {}): {}",
                loc.prefix(),
                out.code,
                out.stderr.trim()
            )),
            (Ok(()), Ok(_)) => {}
        }
    }
    Ok(stats)
}

/// `stat -c '%u %g' <path>`; None when the path does not exist.
fn owner_of(dev: &dyn Device, path: &str) -> Result<Option<(u32, u32)>> {
    let st = dev.run(&root_cmd("stat", &["-c", "%u %g", path]))?;
    let text = st.text();
    let mut it = text.split_whitespace().map(str::parse::<u32>);
    Ok(match (st.code, it.next(), it.next(), it.next()) {
        (0, Some(Ok(u)), Some(Ok(g)), None) => Some((u, g)),
        _ => None,
    })
}

struct Target {
    loc: Location,
    folder: String,
    owner: String,
    tar: tar::Builder<Box<dyn SinkStream>>,
}

fn start_location(dev: &dyn Device, pkg: &str, app_uid: u32, loc: Location) -> Result<Target> {
    let folder = loc.folder(pkg, dev.info().sdk);
    if let Some(view) = loc.view(pkg) {
        run_ok(dev, &root_cmd("mkdir", &["-p", &view]))?;
    }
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
        &outside_keep(&folder)
            .args(["-exec", "rm", "-rf", "{}", "+"])
            .root(),
    )?;
    let sink = dev.write_stream(&root_cmd("tar", &["-x", "-f", "-", "-C", &folder]))?;
    Ok(Target {
        loc,
        folder,
        owner,
        tar: tar::Builder::new(sink),
    })
}

fn finish_location(dev: &dyn Device, t: Target) -> Result<()> {
    let Target {
        folder, owner, tar, ..
    } = t;
    let out = tar.into_inner()?.finish()?;
    if out.code != 0 {
        return Err(Error::Command {
            cmd: format!("tar -x -f - -C {folder}"),
            code: out.code,
            stderr: out.stderr,
        });
    }
    run_ok(dev, &root_cmd("chown", &[&owner, &folder]))?;
    run_ok(
        dev,
        &outside_keep(&folder)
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
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    force_stop(dev, pkg)?;
    let mut stats = DataStats::default();
    let mut done: Vec<Location> = Vec::new();
    let mut open: Option<Target> = None;
    for part in parts {
        let mut ar = open_part(root, part, password)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            let full = safe_rel_path(&e.path()?.to_string_lossy())?;
            let (prefix, rel) = full
                .split_once('/')
                .ok_or_else(|| Error::UnsafePath(full.clone()))?;
            let loc =
                Location::from_prefix(prefix).ok_or_else(|| Error::UnsafePath(full.clone()))?;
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
                open = Some(start_location(dev, pkg, app_uid, loc)?);
            }
            let Some(kind) = entry_kind(&e, rel, &mut stats.warnings)? else {
                continue;
            };
            let size = match kind {
                EntryKind::File { size } => Some(size),
                _ => None,
            };
            let meta = EntryMeta {
                path: rel.to_string(),
                mtime: e.header().mtime().unwrap_or(0),
                mode: e.header().mode().unwrap_or(0o600),
                kind,
            };
            let t = open.as_mut().expect("opened above");
            append_entry(
                &mut t.tar,
                &meta,
                &mut Counting {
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
    if let Some(t) = open.take() {
        finish_location(dev, t)?;
    }
    force_stop(dev, pkg)?;
    Ok(stats)
}

/// Replaces the app's data with the backup's (spec §8.6). Nothing is changed unless the
/// phone has root and the app is installed. Journaled; the entry is cleared only when
/// every location is done, so a half-replaced app is reported by the next run.
pub fn restore_data(
    dev: &dyn Device,
    journal: &Journal,
    pkg: &str,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    need_root(dev)?;
    for p in parts {
        verify_checksum(root, p)?;
    }
    let Some((app_uid, _)) = owner_of(dev, &Location::Ce.folder(pkg, dev.info().sdk))? else {
        return Err(Error::Phone(format!(
            "{pkg} is not installed on this phone, so its data was not restored"
        )));
    };
    let serial = dev.info().serial.clone();
    journal.record(
        &serial,
        Change::AppDataRestore {
            package: pkg.to_string(),
        },
    )?;
    let stats = restore_locations(dev, pkg, app_uid, root, parts, password, progress)?;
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
    use crate::capability::CategoryId;
    use crate::cmd::RootMode;
    use crate::device::fake::{FakeApp, FakeDevice};
    use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSpec};
    use crate::journal::Journal;

    const P: &str = "com.example.chat";

    fn rooted(sdk: u32) -> FakeDevice {
        FakeDevice::android(sdk).with_root(RootMode::Adbd)
    }

    fn seed(d: &FakeDevice) {
        d.install_app(FakeApp::new(P, 7));
        d.put_file(
            &format!("/data/data/{P}/files/hello.txt"),
            b"hello",
            1_600_000_000,
        );
        d.put_file(&format!("/data/data/{P}/shared_prefs/p.xml"), b"<map/>", 1);
        d.put_file(&format!("/data/data/{P}/cache/big.tmp"), b"cache", 1);
        d.put_link(&format!("/data/data/{P}/lib"), "/data/app/x/lib/arm64");
        d.put_file(&format!("/data/user_de/0/{P}/files/de.txt"), b"de", 1);
        d.put_file(
            &format!("/data/media/0/Android/data/{P}/files/ext.txt"),
            b"ext",
            1,
        );
    }

    /// API 34: obb lives under /data/media/0/Android/obb (spike 2026-12-21, change 5a);
    /// /data/media/obb is the Android ≤ 10 place and is not read on 30+.
    fn seeded() -> FakeDevice {
        let d = rooted(34);
        seed(&d);
        d.put_file(
            &format!("/data/media/0/Android/obb/{P}/main.7.obb"),
            b"obb",
            1,
        );
        d.put_file(&format!("/data/media/obb/{P}/stale.obb"), b"stale", 1);
        d
    }

    fn writer(root: &Path, series: &str) -> PartSeriesWriter {
        PartSeriesWriter::new(PartSpec {
            root: root.into(),
            series: series.into(),
            category: CategoryId::AppData,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        })
    }

    fn backup_of(dev: &FakeDevice, root: &Path) -> (DataStats, Vec<PartInfo>) {
        let mut w = writer(root, &format!("apps/{P}/data"));
        let st = backup_data(dev, P, &mut w, &mut |_| {}).unwrap();
        assert!(
            dev.log()
                .iter()
                .any(|c| c == "am force-stop com.example.chat")
        );
        (st, w.finish().unwrap())
    }

    fn backed_up(root: &Path) -> Vec<PartInfo> {
        let (st, parts) = backup_of(&seeded(), root);
        assert_eq!((st.files, st.bytes), (5, 5 + 6 + 2 + 3 + 3));
        parts
    }

    fn names(root: &Path, parts: &[PartInfo]) -> Vec<String> {
        let mut ar = crate::format::part::open_part(root, &parts[0], None).unwrap();
        ar.entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn folders_follow_the_android_version() {
        assert_eq!(Location::Ce.folder(P, 37), format!("/data/data/{P}"));
        assert_eq!(Location::De.folder(P, 37), format!("/data/user_de/0/{P}"));
        assert_eq!(
            Location::Ext.folder(P, 29),
            format!("/data/media/0/Android/data/{P}")
        );
        assert_eq!(Location::Obb.folder(P, 29), format!("/data/media/obb/{P}"));
        assert_eq!(
            Location::Obb.folder(P, 30),
            format!("/data/media/0/Android/obb/{P}")
        );
        assert_eq!(
            Location::Obb.view(P),
            Some(format!("/storage/emulated/0/Android/obb/{P}"))
        );
        assert_eq!(Location::Ce.view(P), None);
        assert_eq!(Location::from_prefix("obb"), Some(Location::Obb));
        assert_eq!(Location::from_prefix("cache"), None);
    }

    #[test]
    fn backs_up_four_locations_without_caches_or_lib() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let names = names(tmp.path(), &parts);
        for want in [
            "ce/files/hello.txt",
            "ce/shared_prefs/p.xml",
            "de/files/de.txt",
            "ext/files/ext.txt",
            "obb/main.7.obb",
        ] {
            assert!(names.iter().any(|n| n == want), "{want} in {names:?}");
        }
        assert!(
            names
                .iter()
                .all(|n| !n.contains("cache") && !n.starts_with("ce/lib") && !n.contains("stale")),
            "{names:?}"
        );
        assert!(names.iter().all(|n| {
            ["ce/", "de/", "ext/", "obb/"]
                .iter()
                .any(|p| n.starts_with(p))
        }));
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
        let st = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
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

    /// Android ≤ 10 (sdcardfs): obb under /data/media/obb, and the lower folders belong to
    /// media_rw, which stays as it is.
    #[test]
    fn android_10_uses_its_own_obb_folder_and_keeps_the_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let src = rooted(29);
        seed(&src);
        src.put_file(&format!("/data/media/obb/{P}/main.7.obb"), b"obb", 1);
        let (st, parts) = backup_of(&src, tmp.path());
        assert_eq!(st.files, 5);
        assert!(names(tmp.path(), &parts).contains(&"obb/main.7.obb".to_string()));
        let target = rooted(29);
        target.install_app(FakeApp::new(P, 7));
        let journal = Journal::new(tmp.path().join(".state"));
        restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
        let obb = format!("/data/media/obb/{P}/main.7.obb");
        assert_eq!(target.file(&obb).map(|f| f.0), Some(b"obb".to_vec()));
        assert_eq!(target.owner(&obb), Some((1023, 1023)));
    }

    #[test]
    fn an_app_that_is_not_installed_is_reported_and_nothing_is_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {})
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
        assert!(restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).is_err());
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
        let err = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("root"), "{err}");
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
        let mut w = writer(&tmp.path().join("x"), "apps/x.y/data");
        assert!(backup_data(&target, P, &mut w, &mut |_| {}).is_err());
        w.abort();
        assert!(target.log().is_empty(), "{:?}", target.log());
    }

    #[test]
    fn sizes_per_app() {
        let sizes = data_sizes(&seeded(), &[P.to_string(), "x.y".to_string()]).unwrap();
        // ce, de, ext and obb hold a few bytes each; the fake du rounds each folder up to 1 KiB.
        assert_eq!(sizes[P], 4 * 1024, "{sizes:?}");
        assert_eq!(sizes.get("x.y").copied().unwrap_or(0), 0);
    }
}
