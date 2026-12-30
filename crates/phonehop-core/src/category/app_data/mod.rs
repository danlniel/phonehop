//! App data, root on both phones: an app's four folders, without caches.

use std::collections::BTreeMap;

use crate::device::cmd::Cmd;
use crate::device::listing::{list_names, whole_answer};
use crate::device::parse::{du_sizes, parse_names};
use crate::device::root_shell::{root_cmd, run_ok};
use crate::device::{Device, STORAGE_ROOT};
use crate::error::one_line;
use crate::{Error, Result};

mod backup;
mod kept_settings;
mod long_links;
mod restore;

pub use backup::backup;
pub use kept_settings::{KeptSettings, keep_settings, put_back};
#[cfg(any(test, feature = "fake"))]
pub use long_links::READ_LINKS_SCRIPT;
pub use restore::restore;

/// Never backed up, never replaced: caches, and the link to the app's native code.
const NEVER_TOUCHED: [&str; 3] = ["cache", "code_cache", "lib"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataFolder {
    Ce,
    De,
    Ext,
    Obb,
}

impl DataFolder {
    pub const ALL: [DataFolder; 4] = [
        DataFolder::Ce,
        DataFolder::De,
        DataFolder::Ext,
        DataFolder::Obb,
    ];

    pub fn prefix(self) -> &'static str {
        match self {
            DataFolder::Ce => "ce",
            DataFolder::De => "de",
            DataFolder::Ext => "ext",
            DataFolder::Obb => "obb",
        }
    }

    pub fn from_prefix(s: &str) -> Option<DataFolder> {
        DataFolder::ALL.into_iter().find(|l| l.prefix() == s)
    }

    /// The real folder (for ext/obb the one under /data/media, never the storage view).
    /// Android 9 keeps obb files in one place for all users. From Android 10 on each user has
    /// their own, but see `places`.
    pub fn folder(self, pkg: &str, sdk: u32) -> String {
        match self {
            DataFolder::Ce => format!("/data/data/{pkg}"),
            DataFolder::De => format!("/data/user_de/0/{pkg}"),
            DataFolder::Ext => format!("/data/media/0/Android/data/{pkg}"),
            DataFolder::Obb if sdk <= 28 => format!("/data/media/obb/{pkg}"),
            DataFolder::Obb => format!("/data/media/0/Android/obb/{pkg}"),
        }
    }

    /// Every place this Android version may keep it in, the likely one first: an Android 10
    /// with the kernel of Android 9 still has obb files in the old place (`unshared_obb` in
    /// Android's sdcard.cpp).
    fn places(self, pkg: &str, sdk: u32) -> Vec<String> {
        let mut places = vec![self.folder(pkg, sdk)];
        if self == DataFolder::Obb && sdk == 29 {
            places.push(self.folder(pkg, 28));
        }
        places
    }

    /// The folder this phone uses. It only asks when there is more than one place.
    fn find(self, dev: &dyn Device, pkg: &str) -> Result<String> {
        let sdk = dev.info().sdk;
        let places = self.places(pkg, sdk);
        if places.len() > 1 {
            for place in places {
                if list_folder(dev, &place)?.is_some() {
                    return Ok(place);
                }
            }
        }
        Ok(self.folder(pkg, sdk))
    }

    /// Does this name directly in the folder stay out of backups, and on the phone in a
    /// restore? In shared storage `Cache` is the same folder as `cache`. `Lib` there is not
    /// the link to the app's code but a folder of its own.
    fn never_touches(self, name: &str) -> bool {
        NEVER_TOUCHED.iter().any(|never| {
            if self.ignores_case_of(never) {
                name.eq_ignore_ascii_case(never)
            } else {
                name == *never
            }
        })
    }

    fn ignores_case_of(self, never_touched: &str) -> bool {
        self.is_in_shared_storage() && never_touched != "lib"
    }

    /// There `A` and `a` are one name, and there are no links.
    fn is_in_shared_storage(self) -> bool {
        matches!(self, DataFolder::Ext | DataFolder::Obb)
    }

    /// The app's own folders, by every name an absolute link to them may use. None for ext
    /// and obb: shared storage holds no links.
    fn targets_of_links(self, pkg: &str) -> Vec<String> {
        match self {
            DataFolder::Ce | DataFolder::De => ["/data/data", "/data/user/0", "/data/user_de/0"]
                .map(|folder| format!("{folder}/{pkg}"))
                .to_vec(),
            DataFolder::Ext | DataFolder::Obb => Vec::new(),
        }
    }

    /// The storage view of ext/obb: creating the folder there lets Android set it up.
    pub fn view(self, pkg: &str) -> Option<String> {
        match self {
            DataFolder::Ext => Some(format!("{STORAGE_ROOT}/Android/data/{pkg}")),
            DataFolder::Obb => Some(format!("{STORAGE_ROOT}/Android/obb/{pkg}")),
            DataFolder::Ce | DataFolder::De => None,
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

/// The names in a folder, or None when there is no such folder. Every other failure is an
/// error: a folder that cannot be listed is not an empty one.
fn list_folder(dev: &dyn Device, folder: &str) -> Result<Option<Vec<String>>> {
    let (list, out) = whole_answer(dev, list_names(folder).root())?;
    if out.code == 0 {
        return Ok(Some(parse_names(&list, folder)));
    }
    if out.stderr.contains("No such file or directory") {
        return Ok(None);
    }
    Err(cannot_list(folder, &out.stderr))
}

fn cannot_list(folder: &str, why: &str) -> Error {
    Error::Phone(format!(
        "the app's folder {folder} could not be listed: {}",
        one_line(why)
    ))
}

/// `find <folder> -mindepth 1 -maxdepth 1 ! -name cache ! -name code_cache ! -name lib`, with
/// `-iname` where the case does not count: everything in the folder that is replaced.
fn find_replaceable(loc: DataFolder, folder: &str) -> Cmd {
    let mut cmd = Cmd::new("find").args([folder, "-mindepth", "1", "-maxdepth", "1"]);
    for never in NEVER_TOUCHED {
        let test = if loc.ignores_case_of(never) {
            "-iname"
        } else {
            "-name"
        };
        cmd = cmd.args(["!", test, never]);
    }
    cmd
}

/// Bytes of app data per package (root `du`, 50 packages per call); missing folders are 0.
pub fn sizes(dev: &dyn Device, packages: &[String]) -> Result<BTreeMap<String, u64>> {
    let sdk = dev.info().sdk;
    let mut sizes = BTreeMap::new();
    for chunk in packages.chunks(50) {
        let paths: Vec<String> = chunk
            .iter()
            .flat_map(|p| DataFolder::ALL.map(|l| l.places(p, sdk)))
            .flatten()
            .collect();
        let cmd = Cmd::new("du").args(["-s", "-k"]);
        let out = dev.run(&cmd.args(paths.clone()).root())?;
        // du exits non-zero for a folder that does not exist and still prints the others.
        for (path, kb) in du_sizes(&String::from_utf8_lossy(&out.stdout), &paths) {
            if let Some(pkg) = chunk.iter().find(|p| {
                let mut folders = DataFolder::ALL.iter();
                folders.any(|l| l.places(p, sdk).contains(&path))
            }) {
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

/// Without a user, Android stops the app for every user of the phone: a work profile's copy
/// too, which then gets no messages until it is opened there.
fn force_stop(dev: &dyn Device, pkg: &str) -> Result<()> {
    run_ok(dev, &root_cmd("am", &["force-stop", "--user", "0", pkg])).map(|_| ())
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

    /// API 34: obb lives under /data/media/0/Android/obb (tried 2026-12-21);
    /// /data/media/obb is the place of Android 9 and some Android 10, and is not read on 30+.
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
        let st = backup(dev, P, &mut w, &mut |_| {}).unwrap();
        assert!(
            dev.log()
                .iter()
                .any(|c| c == "am force-stop --user 0 com.example.chat")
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
        assert_eq!(DataFolder::Ce.folder(P, 37), format!("/data/data/{P}"));
        assert_eq!(DataFolder::De.folder(P, 37), format!("/data/user_de/0/{P}"));
        assert_eq!(
            DataFolder::Ext.folder(P, 29),
            format!("/data/media/0/Android/data/{P}")
        );
        for (sdk, obb) in [
            (28, format!("/data/media/obb/{P}")),
            (29, format!("/data/media/0/Android/obb/{P}")),
            (30, format!("/data/media/0/Android/obb/{P}")),
        ] {
            assert_eq!(DataFolder::Obb.folder(P, sdk), obb, "{sdk}");
        }
        assert_eq!(
            DataFolder::Obb.view(P),
            Some(format!("/storage/emulated/0/Android/obb/{P}"))
        );
        assert_eq!(DataFolder::Ce.view(P), None);
        assert_eq!(DataFolder::from_prefix("obb"), Some(DataFolder::Obb));
        assert_eq!(DataFolder::from_prefix("cache"), None);
    }

    #[test]
    fn sizes_per_app() {
        let sizes = sizes(&seeded(), &[P.to_string(), "x.y".to_string()]).unwrap();
        // ce, de, ext and obb hold a few bytes each; the fake du rounds each folder up to 1 KiB.
        assert_eq!(sizes[P], 4 * 1024, "{sizes:?}");
        assert_eq!(sizes.get("x.y").copied().unwrap_or(0), 0);
    }

    /// Android 10 keeps obb files with the user's other files, and Android 9 in one place for
    /// all users. An Android 10 with the kernel of Android 9 still does it the old way.
    #[test]
    fn obb_files_are_found_where_this_phone_keeps_them() {
        let new = format!("/data/media/0/Android/obb/{P}");
        let old = format!("/data/media/obb/{P}");
        for (sdk, folder) in [(28, &old), (29, &new), (29, &old), (30, &new)] {
            let tmp = tempfile::tempdir().unwrap();
            let d = rooted(sdk);
            seed(&d);
            d.put_file(&format!("{folder}/main.7.obb"), b"obb", 1);
            let (_, parts) = backup_of(&d, tmp.path());
            let names = names(tmp.path(), &parts);
            let found = names.iter().any(|n| n == "obb/main.7.obb");
            assert!(found, "{sdk} {folder}: {names:?}");
            let sizes = sizes(&d, &[P.to_string()]).unwrap();
            assert_eq!(sizes[P], 4 * 1024, "{sdk} {folder}: {sizes:?}");
        }
    }
}
