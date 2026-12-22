//! App data (spec §8.6), root on both phones: an app's four folders, without caches.

use std::collections::BTreeMap;
use std::io::Read;

use crate::device::cmd::Cmd;
use crate::device::parse::parse_du_k;
use crate::device::root_shell::{root_cmd, run_ok};
use crate::device::{Device, STORAGE_ROOT};
use crate::format::safe_path::check_link_target;
use crate::format::tar_entry::EntryKind;
use crate::{Error, Result};

mod backup;
mod restore;

pub use backup::backup_data;
pub use restore::restore_data;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::format::PartInfo;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::model::category::CategoryId;
    use crate::model::phone::RootMode;
    use crate::test_support::part_spec;
    use std::path::Path;

    pub(super) const P: &str = "com.example.chat";

    pub(super) fn rooted(sdk: u32) -> FakeDevice {
        FakeDevice::android(sdk).with_root(RootMode::Adbd)
    }

    pub(super) fn seed(d: &FakeDevice) {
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
    pub(super) fn seeded() -> FakeDevice {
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

    pub(super) fn writer(root: &Path, series: &str) -> PartSeriesWriter {
        PartSeriesWriter::new(part_spec(root, series, CategoryId::AppData))
    }

    pub(super) fn backup_of(dev: &FakeDevice, root: &Path) -> (DataStats, Vec<PartInfo>) {
        let mut w = writer(root, &format!("apps/{P}/data"));
        let st = backup_data(dev, P, &mut w, &mut |_| {}).unwrap();
        assert!(
            dev.log()
                .iter()
                .any(|c| c == "am force-stop com.example.chat")
        );
        (st, w.finish().unwrap())
    }

    pub(super) fn backed_up(root: &Path) -> Vec<PartInfo> {
        let (st, parts) = backup_of(&seeded(), root);
        assert_eq!((st.files, st.bytes), (5, 5 + 6 + 2 + 3 + 3));
        parts
    }

    pub(super) fn names(root: &Path, parts: &[PartInfo]) -> Vec<String> {
        let mut ar = crate::format::part_reader::open_part(root, &parts[0], None).unwrap();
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
    fn sizes_per_app() {
        let sizes = data_sizes(&seeded(), &[P.to_string(), "x.y".to_string()]).unwrap();
        // ce, de, ext and obb hold a few bytes each; the fake du rounds each folder up to 1 KiB.
        assert_eq!(sizes[P], 4 * 1024, "{sizes:?}");
        assert_eq!(sizes.get("x.y").copied().unwrap_or(0), 0);
    }
}
