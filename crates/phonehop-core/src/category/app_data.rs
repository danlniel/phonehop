//! App data (spec §8.6), root on both phones: an app's four folders, without caches.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;

use crate::category::shared_storage::Counting;
use crate::device::cmd::Cmd;
use crate::device::parse::{parse_df_available_kb, parse_du_k, parse_ls};
use crate::device::{CmdOutput, Device, STORAGE_ROOT, SinkStream};
use crate::format::part::{
    EntryKind, EntryMeta, PartSeriesWriter, append_entry, open_part, verify_checksum,
};
use crate::format::safe_path::{check_link_target, safe_rel_path};
use crate::format::{PartInfo, Password};
use crate::journal::{Change, Journal};
use crate::{Error, Result};

/// Never backed up, never replaced: caches, and the link to the app's native code.
pub const KEEP: [&str; 3] = ["cache", "code_cache", "lib"];

/// Lower uids belong to Android itself (settings, phone, SMS database). Apps, also those a
/// phone comes with, start here.
const FIRST_APP_UID: u32 = 10_000;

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

/// Takes a stream's place in a `tar::Builder` once the stream itself is finished.
struct Closed;

impl Write for Closed {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for Closed {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        Err(Error::Format("the stream is closed".into()))
    }
}

struct Target {
    loc: Location,
    folder: String,
    owner: String,
    tar: tar::Builder<Box<dyn SinkStream>>,
    /// Links this restore sent: root's tar would follow them, so nothing goes below one.
    links: BTreeSet<String>,
}

impl Target {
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

    /// Ends the stream. The phone's own answer says more than our failed write: a lost
    /// phone or a full disk both reach us as a broken pipe first.
    fn close(&mut self, sent: Result<()>) -> Result<()> {
        let sent = sent.and_then(|()| Ok(self.tar.finish()?));
        let out = std::mem::replace(self.tar.get_mut(), Box::new(Closed)).finish();
        match (sent, out) {
            (_, Err(e @ Error::DeviceGone(_))) => Err(e),
            (sent, Ok(out))
                if out.code != 0 && sent.as_ref().err().is_none_or(Error::is_broken_pipe) =>
            {
                Err(Error::Command {
                    cmd: format!("tar -x -f - -C {}", self.folder),
                    code: out.code,
                    stderr: out.stderr,
                })
            }
            (Err(e), _) | (Ok(()), Err(e)) => Err(e),
            (Ok(()), Ok(_)) => Ok(()),
        }
    }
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
        links: BTreeSet::new(),
    })
}

fn finish_location(dev: &dyn Device, mut t: Target) -> Result<()> {
    t.close(Ok(()))?;
    let Target { folder, owner, .. } = t;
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
    let mut open: Option<Target> = None;
    let sent = send_entries(
        dev, pkg, app_uid, root, parts, password, &mut open, &mut stats, progress,
    );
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
#[allow(clippy::too_many_arguments)]
fn send_entries(
    dev: &dyn Device,
    pkg: &str,
    app_uid: u32,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    open: &mut Option<Target>,
    stats: &mut DataStats,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let mut done: Vec<Location> = Vec::new();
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
            // Kept on the phone, and `lib` is a link out of the app's folder. No backup of
            // ours holds them.
            if KEEP.contains(&rel.split('/').next().unwrap_or(rel)) {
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
            let Some(kind) = entry_kind(&e, rel, &mut stats.warnings)? else {
                continue;
            };
            if matches!(kind, EntryKind::Symlink { .. }) {
                // Shared storage holds none, and it folds names (case, accents) in ways
                // `through_link` could not follow.
                if matches!(loc, Location::Ext | Location::Obb) {
                    stats
                        .warnings
                        .push(format!("skipped {full}: shared storage holds no links"));
                    continue;
                }
                t.links.insert(rel.to_string());
            }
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
    Ok(())
}

/// Left free on the phone, as for photos and files: Android slows down when it is full.
const RESERVE: u64 = 100 * 1024 * 1024;
const BLOCK: u64 = 4096;

/// Space the backup's entries take on the phone (whole blocks) and the locations they are in.
fn wanted_space(
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
) -> Result<(u64, Vec<Location>)> {
    let (mut bytes, mut locations) = (0u64, Vec::new());
    for part in parts {
        for entry in open_part(root, part, password)?.entries()? {
            let e = entry?;
            bytes = bytes.saturating_add(e.size().div_ceil(BLOCK).max(1).saturating_mul(BLOCK));
            let path = e.path()?;
            let prefix = path.components().next().map(|c| c.as_os_str());
            if let Some(l) = prefix
                .and_then(|p| p.to_str())
                .and_then(Location::from_prefix)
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
fn check_space(
    dev: &dyn Device,
    pkg: &str,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
) -> Result<()> {
    let df = dev.run(&Cmd::new("df").args(["-k", STORAGE_ROOT]))?;
    let Ok(free_kb) = parse_df_available_kb(&df.text()) else {
        return Ok(());
    };
    let free = free_kb.saturating_mul(1024);
    let at_most = parts.iter().fold(RESERVE, |n, p| {
        n.saturating_add(p.uncompressed_bytes)
            .saturating_add(p.entries.saturating_mul(BLOCK))
    });
    if at_most <= free {
        return Ok(()); // nearly always: no need to read the parts twice
    }
    let (needed, locations) = wanted_space(root, parts, password)?;
    let mut freed = 0u64;
    for loc in locations {
        let du = outside_keep(&loc.folder(pkg, dev.info().sdk))
            .args(["-exec", "du", "-s", "-k", "{}", "+"])
            .root();
        for (_, kb) in parse_du_k(&dev.run(&du)?.text()) {
            freed = freed.saturating_add(kb.saturating_mul(1024));
        }
    }
    let available = free.saturating_add(freed);
    if needed <= freed || needed.saturating_add(RESERVE) <= available {
        return Ok(());
    }
    Err(Error::Phone(format!(
        "not enough free space on the phone for this app's data (need {} MB, have {} MB); it was left as it is",
        needed.saturating_add(RESERVE).div_ceil(1_048_576),
        available / 1_048_576
    )))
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
        check_space(dev, pkg, root, parts, password)?;
    }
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
    use crate::device::cmd::RootMode;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSpec};
    use crate::journal::Journal;
    use crate::model::capability::CategoryId;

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
        let st = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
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
        let st = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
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
        let err =
            restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err}");
        restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    /// tar's own message (like "No space left on device"), not "broken pipe".
    #[test]
    fn a_tar_that_gives_up_midway_is_quoted() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let target = rooted(34);
        target.install_app(FakeApp::new(P, 7));
        target.cut_next_restore_after(600);
        target.fail_next_restore_exit(1);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {})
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
        let err = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {})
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
            let r = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {});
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
        let first = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {});
        assert!(matches!(first, Err(Error::DeviceGone(_))), "{first:?}");
        restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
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
        let st = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {}).unwrap();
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
        let err = restore_data(&target, &journal, P, tmp.path(), &parts, None, &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("part of Android"), "{err}");
        assert!(target.exists(&old));
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn sizes_per_app() {
        let sizes = data_sizes(&seeded(), &[P.to_string(), "x.y".to_string()]).unwrap();
        // ce, de, ext and obb hold a few bytes each; the fake du rounds each folder up to 1 KiB.
        assert_eq!(sizes[P], 4 * 1024, "{sizes:?}");
        assert_eq!(sizes.get("x.y").copied().unwrap_or(0), 0);
    }
}
