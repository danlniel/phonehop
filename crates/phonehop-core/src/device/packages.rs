//! The apps installed on the phone: `pm list packages`, `pm path`, `dumpsys package`.

use std::collections::{BTreeMap, BTreeSet};

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::parse::{FileStat, STAT_FORMAT, parse_stat_listing};
use crate::model::package_name::valid_package;
use crate::{Error, Result};

/// `pm path` for many packages in one adb call; packages are the positional arguments. Each
/// package's answer ends with `@end <package>`: adb before 35.0.1 ends with 0 when it loses
/// the phone, and a cut answer would look like an app without files.
pub const APK_PATHS_SCRIPT: &str =
    "for p in \"$@\"; do echo \"@pkg $p\"; pm path \"$p\"; echo \"@end $p\"; done";

/// The phone's owner. phonehop backs up and restores the apps of this user only.
pub const OWNER: &str = "0";

/// Packages per `pm path` script call.
pub const PKG_BATCH: usize = 100;
/// Bytes of arguments per command line (adb and older phones have limits).
pub const ARGS_BATCH_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedApp {
    pub package: String,
    pub version_code: u64,
    pub installer: Option<String>,
    pub uid: u32,
}

/// `pm list packages [-3] [-i] [-U] [--show-versioncode]`:
/// `package:<pkg> versionCode:<n>  installer=<pkg|null> uid:<n>`, fields in any order.
pub fn parse_list_packages(out: &str) -> Vec<ListedApp> {
    out.lines()
        .filter_map(|l| {
            let mut toks = l.split_whitespace();
            let first = toks.next()?.strip_prefix("package:")?;
            let package = first.rsplit_once('=').map_or(first, |(_, p)| p).to_string();
            let mut app = ListedApp {
                package,
                version_code: 0,
                installer: None,
                uid: 0,
            };
            for t in toks {
                if let Some(v) = t.strip_prefix("versionCode:") {
                    app.version_code = v.parse().unwrap_or(0);
                } else if let Some(v) = t.strip_prefix("installer=") {
                    app.installer = (v != "null" && !v.is_empty()).then(|| v.to_string());
                } else if let Some(v) = t.strip_prefix("uid:") {
                    app.uid = v
                        .split(',')
                        .next()
                        .and_then(|u| u.parse().ok())
                        .unwrap_or(0);
                }
            }
            valid_package(&app.package).then_some(app)
        })
        .collect()
}

/// The packages whose answer in the output of APK_PATHS_SCRIPT is whole.
fn answered(out: &str) -> BTreeSet<String> {
    let ends = out.lines().filter_map(|l| l.strip_prefix("@end "));
    ends.map(|p| p.trim().to_string()).collect()
}

/// Output of APK_PATHS_SCRIPT: package → APK paths, base first as `pm path` prints them.
pub fn parse_apk_paths(out: &str) -> BTreeMap<String, Vec<String>> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cur: Option<String> = None;
    for l in out.lines() {
        if let Some(p) = l.strip_prefix("@pkg ") {
            let p = p.trim().to_string();
            m.entry(p.clone()).or_default();
            cur = Some(p);
        } else if let (Some(c), Some(path)) = (&cur, l.trim().strip_prefix("package:")) {
            m.entry(c.clone()).or_default().push(path.to_string());
        }
    }
    m
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageDetails {
    pub uid: u32,
    pub version_code: u64,
    pub version_name: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    pub installer: Option<String>,
    /// Permissions this version of the app asks for (`requested permissions:`). On API 37
    /// `pm grant` of any other permission exits 0 and grants nothing.
    pub requested: Vec<String>,
    /// Runtime permissions of user 0 that the user granted (not fixed by the system or a
    /// policy, not one-time).
    pub runtime_granted: Vec<String>,
}

fn granted_by_user(t: &str) -> Option<String> {
    let (perm, rest) = t.split_once(": ")?;
    if !rest.starts_with("granted=true") {
        return None;
    }
    let flags = rest.split_once("flags=[").map_or("", |(_, f)| f);
    if ["SYSTEM_FIXED", "POLICY_FIXED", "ONE_TIME"]
        .iter()
        .any(|f| flags.contains(f))
    {
        return None;
    }
    Some(perm.trim().to_string())
}

/// A list inside the package block: its lines are indented deeper than its title.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Requested,
    Runtime,
}

/// The lines below `header` (a line that starts with it), up to the next line that is
/// indented no deeper.
fn block<'a>(out: &'a str, header: &str) -> Option<Vec<&'a str>> {
    let mut lines = out
        .lines()
        .skip_while(|l| !l.trim_start().starts_with(header));
    let first = lines.next()?;
    let indent = first.len() - first.trim_start().len();
    let inside = |l: &&str| l.trim().is_empty() || l.len() - l.trim_start().len() > indent;
    Some(lines.take_while(inside).collect())
}

/// `SharedUserSetting{<hash> <name>/<uid>}` → name.
fn shared_user_name(v: &str) -> Option<String> {
    let inner = v.strip_prefix("SharedUserSetting{")?.strip_suffix('}')?;
    let (_, name_uid) = inner.split_once(' ')?;
    Some(name_uid.rsplit_once('/')?.0.to_string())
}

/// Reads the fields of one block into `d`. Returns the shared user ID the block names.
fn read_block(lines: &[&str], d: &mut PackageDetails) -> Option<String> {
    let (mut user0, mut list, mut shared) = (false, None::<(List, usize)>, None);
    for l in lines {
        let t = l.trim_end_matches('\r').trim_start();
        if t.is_empty() {
            continue;
        }
        let ind = l.len() - l.trim_start().len();
        if let Some((kind, at)) = list {
            if ind > at {
                match kind {
                    List::Runtime if user0 => d.runtime_granted.extend(granted_by_user(t)),
                    List::Runtime => {}
                    List::Requested => {
                        let perm = t.split([':', ' ']).next().unwrap_or("");
                        if !perm.is_empty() {
                            d.requested.push(perm.to_string());
                        }
                    }
                }
                continue;
            }
            list = None;
        }
        if t.starts_with("User ") {
            user0 = t.starts_with("User 0:");
        } else if t.starts_with("runtime permissions:") {
            list = Some((List::Runtime, ind));
        } else if t.starts_with("requested permissions:") {
            list = Some((List::Requested, ind));
        } else if let Some(v) = t.strip_prefix("sharedUser=") {
            shared = shared_user_name(v.trim());
        } else if let Some(v) = t
            .strip_prefix("userId=")
            .or_else(|| t.strip_prefix("appId="))
        {
            // Older Android prints `userId=`, API 37 only `appId=` (same number for user 0).
            d.uid = v
                .split_whitespace()
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
        } else if t.starts_with("versionCode=") {
            for tok in t.split_whitespace() {
                if let Some(v) = tok.strip_prefix("versionCode=") {
                    d.version_code = v.parse().unwrap_or(0);
                } else if let Some(v) = tok.strip_prefix("minSdk=") {
                    d.min_sdk = v.parse().unwrap_or(0);
                } else if let Some(v) = tok.strip_prefix("targetSdk=") {
                    d.target_sdk = v.parse().unwrap_or(0);
                }
            }
        } else if let Some(v) = t.strip_prefix("versionName=") {
            d.version_name = v.to_string();
        } else if let Some(v) = t.strip_prefix("installerPackageName=") {
            d.installer = (v != "null" && !v.is_empty()).then(|| v.to_string());
        }
    }
    shared
}

/// The `Package [<pkg>]` block of `dumpsys package <pkg>`. The permissions of an app with a
/// shared user ID are in the block of that user ID, under "Shared users:".
pub fn parse_dumpsys_package(out: &str, package: &str) -> Result<PackageDetails> {
    let header = format!("Package [{package}]");
    let lines = block(out, &header)
        .ok_or_else(|| Error::Parse(format!("dumpsys package has no {header}")))?;
    let mut d = PackageDetails::default();
    if let Some(name) = read_block(&lines, &mut d) {
        if let Some(lines) = block(out, &format!("SharedUser [{name}]")) {
            let mut shared = PackageDetails::default();
            read_block(&lines, &mut shared);
            // Android grants a permission only to an app of the user ID that asks for it.
            let own = shared.runtime_granted.into_iter();
            d.runtime_granted
                .extend(own.filter(|p| d.requested.contains(p)));
        }
    }
    Ok(d)
}

/// An app on the phone with its APK files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneApp {
    pub listed: ListedApp,
    pub apks: Vec<FileStat>,
    /// APK files `pm path` names that could not be looked at.
    pub unseen: Vec<String>,
}

/// The APK files of an app now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppFiles {
    pub apks: Vec<FileStat>,
    /// Files `pm path` names that could not be looked at.
    pub unseen: Vec<String>,
}

impl PhoneApp {
    pub fn package(&self) -> &str {
        &self.listed.package
    }

    pub fn apk_bytes(&self) -> u64 {
        self.apks.iter().map(|s| s.size).sum()
    }

    /// The folder of the APKs, when they share one (they do on Android 9 and newer).
    pub fn apk_dir(&self) -> Option<String> {
        let dirs: BTreeSet<&str> = self
            .apks
            .iter()
            .filter_map(|s| s.path.rsplit_once('/').map(|(d, _)| d))
            .collect();
        match dirs.into_iter().collect::<Vec<_>>().as_slice() {
            [one] => Some(one.to_string()),
            _ => None,
        }
    }

    /// File names, `base.apk` first.
    pub fn apk_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .apks
            .iter()
            .filter_map(|s| s.path.rsplit_once('/').map(|(_, n)| n.to_string()))
            .collect();
        names.sort_by_key(|n| (n != "base.apk", n.clone()));
        names
    }
}

/// Splits arguments so each command line stays under `max_bytes` (quotes and a space each).
pub fn chunk_args(args: &[String], max_bytes: usize) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, a) in args.iter().enumerate() {
        let n = a.len() + 3;
        if i > start && size + n > max_bytes {
            out.push(&args[start..i]);
            start = i;
            size = 0;
        }
        size += n;
    }
    if start < args.len() {
        out.push(&args[start..]);
    }
    out
}

/// The apps of the phone's owner, user 0. Without a user, Android 13 and newer list those of
/// every user, and fail when one of them may not be asked about (Samsung's Secure Folder, a
/// work profile that does not allow debugging).
fn list(dev: &dyn Device, flags: &[&str]) -> Result<Vec<ListedApp>> {
    let cmd = Cmd::new("pm")
        .args(["list", "packages", "--user", OWNER])
        .args(flags.iter().copied());
    Ok(parse_list_packages(&dev.run(&cmd)?.check(&cmd)?.text()))
}

/// The APK files of `packages` (of user 0), with sizes. An answer that is not whole counts as
/// a lost phone.
fn apk_files_of(dev: &dyn Device, packages: &[String]) -> Result<BTreeMap<String, AppFiles>> {
    let mut paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for chunk in packages.chunks(PKG_BATCH) {
        let cmd = Cmd::new("sh")
            .args(["-c", APK_PATHS_SCRIPT, "sh"])
            .args(chunk.iter().cloned());
        let out = dev.run(&cmd)?.text();
        let whole = answered(&out);
        if chunk.iter().any(|p| !whole.contains(p)) {
            return Err(Error::DeviceGone(dev.info().serial.clone()));
        }
        paths.extend(parse_apk_paths(&out));
    }
    let all: Vec<String> = paths.values().flatten().cloned().collect();
    let mut stats: BTreeMap<String, FileStat> = BTreeMap::new();
    for chunk in chunk_args(&all, ARGS_BATCH_BYTES) {
        let cmd = Cmd::new("stat")
            .args(["-c", STAT_FORMAT])
            .args(chunk.iter().cloned());
        for s in parse_stat_listing(&dev.run(&cmd)?.exact_text()) {
            stats.insert(s.path.clone(), s);
        }
    }
    let files = |ps: Vec<String>| {
        let (seen, unseen): (Vec<String>, Vec<String>) =
            ps.into_iter().partition(|p| stats.contains_key(p));
        let apks = seen.iter().filter_map(|p| stats.get(p).cloned()).collect();
        AppFiles { apks, unseen }
    };
    Ok(paths.into_iter().map(|(p, ps)| (p, files(ps))).collect())
}

/// Third-party apps of user 0 with their APK files, sorted by package.
pub fn list_apps(dev: &dyn Device) -> Result<Vec<PhoneApp>> {
    let listed = list(dev, &["-3", "-i", "-U", "--show-versioncode"])?;
    let names: Vec<String> = listed.iter().map(|a| a.package.clone()).collect();
    let mut files = apk_files_of(dev, &names)?;
    let mut apps: Vec<PhoneApp> = listed
        .into_iter()
        .map(|l| {
            let f = files.remove(&l.package).unwrap_or_default();
            PhoneApp {
                listed: l,
                apks: f.apks,
                unseen: f.unseen,
            }
        })
        .collect();
    apps.sort_by(|a, b| a.listed.package.cmp(&b.listed.package));
    Ok(apps)
}

/// The APK files of one app now: an update moves them to a new folder, and the old one is
/// gone. None when the app is no longer installed.
pub fn apk_files(dev: &dyn Device, package: &str) -> Result<Option<AppFiles>> {
    let mut files = apk_files_of(dev, &[package.to_string()])?;
    match files.remove(package) {
        None => Err(Error::DeviceGone(dev.info().serial.clone())),
        Some(f) if f.apks.is_empty() && f.unseen.is_empty() => Ok(None),
        Some(f) => Ok(Some(f)),
    }
}

/// Every installed package (system ones too) → version code.
pub fn installed_versions(dev: &dyn Device) -> Result<BTreeMap<String, u64>> {
    Ok(list(dev, &["--show-versioncode"])?
        .into_iter()
        .map(|a| (a.package, a.version_code))
        .collect())
}

/// Every installed package → uid.
pub fn uids(dev: &dyn Device) -> Result<BTreeMap<String, u32>> {
    Ok(list(dev, &["-U"])?
        .into_iter()
        .map(|a| (a.package, a.uid))
        .collect())
}

/// `dumpsys package`, confirmed by the phone: adb before 35.0.1 ends with 0 when it loses the
/// phone, and a cut answer could lack permissions the app asks for.
pub fn package_details(dev: &dyn Device, package: &str) -> Result<PackageDetails> {
    let cmd = Cmd::new("dumpsys").args(["package", package]).confirmed();
    let out = dev.run(&cmd)?.check(&cmd)?;
    if !out.is_confirmed() {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    parse_dumpsys_package(&out.text(), package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::{FakeApp, FakeDevice, apk_dir};
    use crate::test_support::{CAMERA, fixture};

    const CONTACTS: &str = "android.permission.READ_CONTACTS";

    #[test]
    fn parses_pm_list_packages_from_the_emulator() {
        let apps = parse_list_packages(&fixture("pm-list-packages.txt"));
        let e2e = apps
            .iter()
            .find(|a| a.package == "org.phonehop.e2e")
            .expect("the test app is listed");
        assert_eq!(e2e.version_code, 1);
        assert!(
            e2e.installer
                .as_deref()
                .is_some_and(|i| i.ends_with("packageinstaller")),
            "{e2e:?}"
        );
        assert!(e2e.uid >= 10_000, "{e2e:?}");
    }

    #[test]
    fn parses_list_variants_and_drops_bad_names() {
        let out = "package:com.a.b versionCode:3  installer=null uid:10050\npackage:com.c.d\nnot a line\npackage:../bad versionCode:1\n";
        let v = parse_list_packages(out);
        assert_eq!(
            v,
            vec![
                ListedApp {
                    package: "com.a.b".into(),
                    version_code: 3,
                    installer: None,
                    uid: 10050
                },
                ListedApp {
                    package: "com.c.d".into(),
                    version_code: 0,
                    installer: None,
                    uid: 0
                },
            ]
        );
    }

    #[test]
    fn parses_the_pm_path_script_from_the_emulator() {
        let m = parse_apk_paths(&fixture("pm-path-script.txt"));
        let e2e = &m["org.phonehop.e2e"];
        assert_eq!(e2e.len(), 2, "{e2e:?}");
        assert!(e2e[0].ends_with("/base.apk"), "{e2e:?}");
        assert!(e2e[1].ends_with("/split_config.de.apk"), "{e2e:?}");
    }

    /// API 37 prints the uid as `appId=` (no `userId=` line) and lists the permissions the
    /// app asks for under `requested permissions:` (tried 2026-12-21).
    #[test]
    fn parses_dumpsys_package_from_the_emulator() {
        let d =
            parse_dumpsys_package(&fixture("dumpsys-package-e2e.txt"), "org.phonehop.e2e").unwrap();
        assert_eq!(
            (
                d.version_code,
                d.version_name.as_str(),
                d.min_sdk,
                d.target_sdk
            ),
            (1, "1.1", 28, 34)
        );
        assert!(
            d.installer
                .as_deref()
                .is_some_and(|i| i.ends_with("packageinstaller")),
            "{d:?}"
        );
        assert_eq!(
            d.runtime_granted,
            vec!["android.permission.CAMERA".to_string()]
        );
        assert_eq!(d.uid, 10234);
        assert_eq!(d.requested, vec!["android.permission.CAMERA".to_string()]);
    }

    #[test]
    fn only_permissions_the_user_granted_on_user_0_count() {
        let out = "Packages:\n  Package [com.a.b] (1):\n    userId=10050\n    versionCode=3 minSdk=26 targetSdk=33\n    versionName=3.0\n    installerPackageName=null\n    User 0: ceDataInode=1 installed=true\n      runtime permissions:\n        android.permission.CAMERA: granted=true, flags=[ USER_SET ]\n        android.permission.READ_CONTACTS: granted=false, flags=[ USER_SET ]\n        android.permission.ACCESS_FINE_LOCATION: granted=true, flags=[ ONE_TIME ]\n        android.permission.READ_PHONE_STATE: granted=true, flags=[ SYSTEM_FIXED ]\n        android.permission.RECORD_AUDIO: granted=true\n    User 10: ceDataInode=2 installed=true\n      runtime permissions:\n        android.permission.READ_SMS: granted=true\n\nDexopt state:\n  [com.a.b]\n";
        let d = parse_dumpsys_package(out, "com.a.b").unwrap();
        assert_eq!(
            d.runtime_granted,
            vec![
                "android.permission.CAMERA",
                "android.permission.RECORD_AUDIO"
            ]
        );
        assert_eq!(
            (d.uid, d.version_code, d.min_sdk, d.installer.clone()),
            (10050, 3, 26, None)
        );
        assert!(d.requested.is_empty(), "{d:?}");
        assert!(parse_dumpsys_package("Unable to find package: x.y\n", "x.y").is_err());
    }

    #[test]
    fn requested_permissions_end_at_the_next_field() {
        let out = "Packages:\n  Package [com.a.b] (1):\n    appId=10077\n    requested permissions:\n      android.permission.CAMERA\n      android.permission.READ_EXTERNAL_STORAGE: restricted=true\n    install permissions:\n      android.permission.INTERNET: granted=true\n    User 0: ceDataInode=1 installed=true\n      runtime permissions:\n        android.permission.CAMERA: granted=false, flags=[ USER_SET ]\n";
        let d = parse_dumpsys_package(out, "com.a.b").unwrap();
        assert_eq!(d.uid, 10077);
        assert_eq!(
            d.requested,
            vec![
                "android.permission.CAMERA",
                "android.permission.READ_EXTERNAL_STORAGE"
            ]
        );
        assert!(d.runtime_granted.is_empty());
    }

    #[test]
    fn lists_apps_with_their_apk_files_and_sizes() {
        let d = FakeDevice::android(34);
        d.install_app(FakeApp::new("com.example.chat", 7).with_split("config.de"));
        d.install_app(FakeApp::new("org.example.notes", 2));
        let apps = list_apps(&d).unwrap();
        assert_eq!(apps.len(), 2);
        let chat = &apps[0];
        assert_eq!(chat.package(), "com.example.chat");
        assert_eq!(chat.apk_names(), vec!["base.apk", "split_config.de.apk"]);
        assert_eq!(chat.apk_dir(), Some(apk_dir("com.example.chat")));
        assert!(chat.apk_bytes() > 0);
        assert_eq!(installed_versions(&d).unwrap()["org.example.notes"], 2);
        assert_eq!(uids(&d).unwrap()["com.example.chat"], 10101);
        assert_eq!(
            package_details(&d, "com.example.chat")
                .unwrap()
                .version_code,
            7
        );
    }

    /// Apps with a shared user ID have one set of permissions, which Android prints under
    /// "Shared users:", not with the app.
    #[test]
    fn permissions_of_a_shared_user_id_are_read_where_android_prints_them() {
        for sdk in [28, 29, 34] {
            let d = FakeDevice::android(sdk);
            d.add_user(10);
            let one = FakeApp::new("com.one", 1).sharing_user("com.shared");
            d.install_app(one.granted_now(&[CAMERA]));
            d.install_app(FakeApp::new("com.two", 1).sharing_user("com.shared"));
            d.install_app(FakeApp::new("com.alone", 1).granted_now(&[CONTACTS]));
            for (pkg, want) in [
                ("com.one", &[CAMERA][..]),
                ("com.two", &[]), // it does not ask for it, so it cannot be granted to it
                ("com.alone", &[CONTACTS]),
            ] {
                let got = package_details(&d, pkg).unwrap().runtime_granted;
                assert_eq!(got, want, "{sdk} {pkg}");
            }
        }
    }

    /// adb before 35.0.1 ends with 0 when it loses the phone. A cut answer about APK files
    /// is neither an app that was removed nor one without files.
    #[test]
    fn a_cut_answer_about_apk_files_is_a_lost_phone() {
        let d = FakeDevice::android(34);
        d.install_app(FakeApp::new("com.example.chat", 7).with_split("config.de"));
        let script = "sh -c 'for p in";
        d.cut_next_answer_to(script, "@pkg com.example.chat\n".len(), 0);
        let cut = apk_files(&d, "com.example.chat");
        assert!(matches!(cut, Err(Error::DeviceGone(_))), "{cut:?}");
        d.cut_next_answer_to(script, 0, 0);
        let cut = list_apps(&d);
        assert!(matches!(cut, Err(Error::DeviceGone(_))), "{cut:?}");

        // Only the first file of two can be looked at: the app is no app without a split.
        let whole = apk_files(&d, "com.example.chat").unwrap().unwrap();
        assert_eq!(whole.apks.len(), 2);
        let first = &whole.apks[0];
        let line = format!("{} {} {}//\n", first.size, first.mtime, first.path);
        d.cut_next_answer_to("stat -c", line.len(), 0);
        let half = apk_files(&d, "com.example.chat").unwrap().unwrap();
        assert_eq!(half.unseen, [whole.apks[1].path.clone()]);
    }

    /// Android 13 and newer list the apps of every user unless asked for one.
    #[test]
    fn apps_versions_and_uids_are_those_of_the_owner() {
        let d = FakeDevice::android(34);
        d.add_user(10);
        d.install_app(FakeApp::new("com.both", 2).for_users(&[0, 10]));
        d.install_app(FakeApp::new("com.work", 3).for_users(&[10]));
        let apps = list_apps(&d).unwrap();
        let names: Vec<&str> = apps.iter().map(PhoneApp::package).collect();
        assert_eq!(names, ["com.both"]);
        let versions = installed_versions(&d).unwrap();
        assert!(!versions.contains_key("com.work"), "{versions:?}");
        let uids = uids(&d).unwrap();
        assert_eq!(uids.keys().collect::<Vec<_>>(), ["com.both"]);
        assert!(uids["com.both"] < 100_000, "{uids:?}");
    }

    #[test]
    fn long_argument_lists_are_split() {
        let args: Vec<String> = (0..100)
            .map(|i| format!("/data/app/~~x==/p{i}-y==/base.apk"))
            .collect();
        let chunks = chunk_args(&args, 1000);
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|c| c.iter().map(|a| a.len() + 3).sum::<usize>() <= 1000)
        );
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), 100);
        assert!(chunk_args(&[], 1000).is_empty());
    }
}
