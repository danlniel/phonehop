//! Fake phone: installed apps and the package manager, as `category::apps` calls them.

use std::collections::BTreeMap;
use std::io::Write;

use serde::{Deserialize, Serialize};

use super::FakeDevice;
use crate::Result;
use crate::category::permissions::GRANT_SCRIPT;
use crate::device::cmd::Cmd;
use crate::device::packages::APK_PATHS_SCRIPT;
use crate::device::parse::STAT_FORMAT;
use crate::device::{CmdOutput, SinkStream};

/// What the fake package manager reads from a fake `base.apk` (it is JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ApkInfo {
    package: String,
    version_code: u64,
    version_name: String,
    min_sdk: u32,
    target_sdk: u32,
    signer: String,
    requested: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_user: Option<String>,
}

fn owner_only() -> Vec<u32> {
    vec![0]
}

fn is_owner_only(users: &[u32]) -> bool {
    users == [0]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FakeApp {
    pub package: String,
    pub version_code: u64,
    pub version_name: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    #[serde(default)]
    pub installer: Option<String>,
    #[serde(default)]
    pub uid: u32,
    pub signer: String,
    #[serde(default)]
    pub requested: Vec<String>,
    #[serde(default)]
    pub granted: Vec<String>,
    /// Split names besides `base`, e.g. `config.de` (file `split_config.de.apk`).
    #[serde(default)]
    pub splits: Vec<String>,
    #[serde(default)]
    pub system: bool,
    /// The users that have it. 0 is the phone's owner.
    #[serde(default = "owner_only", skip_serializing_if = "is_owner_only")]
    pub users: Vec<u32>,
    /// `android:sharedUserId`: apps with the same one have one uid and one set of permissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_user: Option<String>,
}

impl FakeApp {
    pub fn new(package: &str, version_code: u64) -> FakeApp {
        FakeApp {
            package: package.to_string(),
            version_code,
            version_name: format!("1.{version_code}"),
            min_sdk: 28,
            target_sdk: 34,
            installer: None,
            uid: 0,
            signer: "dev".into(),
            requested: Vec::new(),
            granted: Vec::new(),
            splits: Vec::new(),
            system: false,
            users: owner_only(),
            shared_user: None,
        }
    }
    pub fn for_users(mut self, users: &[u32]) -> Self {
        self.users = users.to_vec();
        self
    }
    pub fn sharing_user(mut self, name: &str) -> Self {
        self.shared_user = Some(name.to_string());
        self
    }
    pub fn with_split(mut self, split: &str) -> Self {
        self.splits.push(split.to_string());
        self
    }
    pub fn requesting(mut self, perms: &[&str]) -> Self {
        self.requested.extend(perms.iter().map(|p| p.to_string()));
        self
    }
    /// Requested and already granted (as if the user had allowed them).
    pub fn granted_now(mut self, perms: &[&str]) -> Self {
        self = self.requesting(perms);
        self.granted.extend(perms.iter().map(|p| p.to_string()));
        self
    }
    pub fn from_store(mut self, installer: &str) -> Self {
        self.installer = Some(installer.to_string());
        self
    }
    pub fn signed_by(mut self, signer: &str) -> Self {
        self.signer = signer.to_string();
        self
    }

    fn base_apk(&self) -> Vec<u8> {
        serde_json::to_vec(&ApkInfo {
            package: self.package.clone(),
            version_code: self.version_code,
            version_name: self.version_name.clone(),
            min_sdk: self.min_sdk,
            target_sdk: self.target_sdk,
            signer: self.signer.clone(),
            requested: self.requested.clone(),
            shared_user: self.shared_user.clone(),
        })
        .expect("json")
    }

    /// File name → bytes: `base.apk`, then `split_<name>.apk` per split.
    pub fn apk_files(&self) -> Vec<(String, Vec<u8>)> {
        let mut v = vec![("base.apk".to_string(), self.base_apk())];
        for s in &self.splits {
            v.push((
                format!("split_{s}.apk"),
                format!("split {s} of {}", self.package).into_bytes(),
            ));
        }
        v
    }
}

/// Where the fake keeps an app's APK files.
pub fn apk_dir(package: &str) -> String {
    format!("/data/app/~~fake==/{package}-fake==")
}

const CE: &str = "/data/data";
const DE: &str = "/data/user_de/0";

#[derive(Debug, Default)]
pub(super) struct PkgState {
    apps: BTreeMap<String, FakeApp>,
    sessions: BTreeMap<u32, Session>,
    next_session: u32,
    next_uid: u32,
    pub(super) owners: BTreeMap<String, (u32, u32)>,
    pub(super) labels: BTreeMap<String, String>,
    recent_grants: Vec<(String, String, std::time::Instant)>,
    /// Users besides the owner, and whether they are private.
    more_users: Vec<(u32, bool)>,
    /// The APK folder of an app that an update moved away from `apk_dir`.
    folders: BTreeMap<String, String>,
}

/// The uid of an app for one user.
fn uid_of(app: &FakeApp, user: u32) -> u32 {
    user * 100_000 + app.uid
}

impl PkgState {
    fn users(&self) -> Vec<u32> {
        let more = self.more_users.iter().map(|(user, _)| *user);
        std::iter::once(0).chain(more).collect()
    }

    /// `stop` kills the framework without writing what it holds only in memory: grants
    /// younger than the write delay are lost.
    pub(super) fn drop_unwritten_grants(&mut self, delay: Option<std::time::Duration>) {
        let Some(delay) = delay else {
            return;
        };
        for (pkg, perm, at) in std::mem::take(&mut self.recent_grants) {
            if at.elapsed() < delay {
                if let Some(a) = self.apps.get_mut(&pkg) {
                    a.granted.retain(|g| *g != perm);
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct Session {
    installer: Option<String>,
    bypass_low_target: bool,
    /// None: for every user.
    user: Option<u32>,
    files: Vec<(String, Vec<u8>)>,
}

impl FakeDevice {
    /// The wait of an `install-commit`, without holding the state's lock.
    pub(super) fn commit_wait(&self) -> Result<()> {
        let (takes, lost) = {
            let mut st = self.state.lock().unwrap();
            (
                st.faults.commit_takes,
                std::mem::take(&mut st.faults.commit_lost),
            )
        };
        std::thread::sleep(takes);
        if lost {
            return Err(crate::Error::DeviceGone(self.info.serial.clone()));
        }
        Ok(())
    }

    /// Installs `app` as if from a store (test setup and the end of a fake install):
    /// APK files, data folders owned by its uid, a uid kept across updates.
    pub fn install_app(&self, mut app: FakeApp) -> FakeApp {
        let uid = {
            let mut st = self.state.lock().unwrap();
            let p = &mut st.pkg;
            let shared = p
                .apps
                .values()
                .find(|a| a.shared_user.is_some() && a.shared_user == app.shared_user);
            match p.apps.get(&app.package).or(shared) {
                Some(old) => old.uid,
                None if app.uid != 0 => app.uid,
                None => {
                    p.next_uid += 1;
                    10_100 + p.next_uid
                }
            }
        };
        app.uid = uid;
        let dir = apk_dir(&app.package);
        self.remove_tree(&dir);
        for (name, data) in app.apk_files() {
            self.put_file(&format!("{dir}/{name}"), &data, 1_700_000_000);
        }
        for root in [CE, DE] {
            if !app.users.contains(&0) {
                break; // the data of other users is not under these folders
            }
            let d = format!("{root}/{}", app.package);
            let fresh = !self.exists(&d);
            if fresh {
                self.put_dir(&format!("{d}/cache"), 0);
                self.put_dir(&format!("{d}/code_cache"), 0);
            }
            let mut st = self.state.lock().unwrap();
            for p in [d.clone(), format!("{d}/cache"), format!("{d}/code_cache")] {
                st.pkg.owners.insert(p, (uid, uid));
            }
        }
        self.state
            .lock()
            .unwrap()
            .pkg
            .apps
            .insert(app.package.clone(), app.clone());
        app
    }

    /// A second user of the phone, like a work profile, that the shell may ask about.
    pub fn add_user(&self, id: u32) {
        let mut st = self.state.lock().unwrap();
        st.pkg.more_users.push((id, false));
    }

    /// A user the shell may not ask about: Samsung's Secure Folder (150), or a work profile
    /// whose company does not allow debugging.
    pub fn add_private_user(&self, id: u32) {
        let mut st = self.state.lock().unwrap();
        st.pkg.more_users.push((id, true));
    }

    /// Where the APK files of `package` are now.
    fn folder_of(&self, package: &str) -> String {
        let st = self.state.lock().unwrap();
        let moved = st.pkg.folders.get(package).cloned();
        moved.unwrap_or_else(|| apk_dir(package))
    }

    /// Like an update from the store: the next version, in a new folder; the old one is gone.
    pub(super) fn update_in_a_new_folder(&self, package: &str) {
        let Some(mut app) = self.app(package) else {
            return;
        };
        self.remove_tree(&self.folder_of(package));
        app.version_code += 1;
        app.version_name = format!("1.{}", app.version_code);
        let dir = format!("/data/app/~~updated==/{package}-updated==");
        for (name, data) in app.apk_files() {
            self.put_file(&format!("{dir}/{name}"), &data, 1_700_000_001);
        }
        let mut st = self.state.lock().unwrap();
        st.pkg.folders.insert(package.to_string(), dir);
        st.pkg.apps.insert(package.to_string(), app);
    }

    pub fn app(&self, package: &str) -> Option<FakeApp> {
        self.state.lock().unwrap().pkg.apps.get(package).cloned()
    }

    pub fn apps(&self) -> Vec<FakeApp> {
        self.state
            .lock()
            .unwrap()
            .pkg
            .apps
            .values()
            .cloned()
            .collect()
    }

    /// Like `pm uninstall`: the app, its APKs and all its data go.
    pub fn uninstall_app(&self, package: &str) {
        let folder = self.folder_of(package);
        let mut st = self.state.lock().unwrap();
        st.pkg.apps.remove(package);
        st.pkg.folders.remove(package);
        drop(st);
        for d in [
            folder,
            format!("{CE}/{package}"),
            format!("{DE}/{package}"),
            format!("/data/media/0/Android/data/{package}"),
            format!("/data/media/0/Android/obb/{package}"),
            format!("/data/media/obb/{package}"),
        ] {
            self.remove_tree(&d);
            let prefix = format!("{d}/");
            let mut st = self.state.lock().unwrap();
            st.pkg
                .owners
                .retain(|p, _| *p != d && !p.starts_with(&prefix));
            st.pkg
                .labels
                .retain(|p, _| *p != d && !p.starts_with(&prefix));
        }
    }

    pub fn open_sessions(&self) -> usize {
        self.state.lock().unwrap().pkg.sessions.len()
    }

    pub fn owner(&self, path: &str) -> Option<(u32, u32)> {
        self.state.lock().unwrap().pkg.owners.get(path).copied()
    }

    pub fn label(&self, path: &str) -> Option<String> {
        self.state.lock().unwrap().pkg.labels.get(path).cloned()
    }
}

/// Like the phone (API 37): `Failure [...]` on **stdout**, exit 1, stderr empty.
fn fail(code: &str, msg: &str) -> CmdOutput {
    FakeDevice::out(1, format!("Failure [{code}: {msg}]\n"), "")
}

/// `--user N` in `flags`, and the other flags.
fn take_user<'a>(flags: &[&'a str]) -> (Option<u32>, Vec<&'a str>) {
    let Some(at) = flags.iter().position(|f| *f == "--user") else {
        return (None, flags.to_vec());
    };
    let user = flags.get(at + 1).and_then(|u| u.parse().ok());
    (
        Some(user.expect("--user needs a number")),
        [&flags[..at], &flags[at + 2..]].concat(),
    )
}

/// Without `--user`: the owner's apps, and from Android 13 on those of every user
/// (`runListPackages` in PackageManagerShellCommand).
fn list_packages(dev: &FakeDevice, flags: &[&str]) -> CmdOutput {
    let (user, flags) = take_user(flags);
    if flags
        .iter()
        .any(|f| !matches!(*f, "-3" | "-i" | "-U" | "--show-versioncode"))
    {
        return FakeDevice::out(1, "", "fake: unknown pm list flag");
    }
    let (all, private) = {
        let st = dev.state.lock().unwrap();
        let private = st.pkg.more_users.iter().filter(|(_, private)| *private);
        let private: Vec<u32> = private.map(|(user, _)| *user).collect();
        (st.pkg.users(), private)
    };
    let users = match user {
        Some(user) => vec![user],
        None if dev.info.sdk >= 33 => all,
        None => owner_only(),
    };
    if let Some(user) = users.iter().find(|u| private.contains(u)) {
        return FakeDevice::out(
            255,
            "",
            &format!(
                "\nException occurred while executing 'list':\njava.lang.SecurityException: Shell does not have permission to access user {user}\n"
            ),
        );
    }
    let has = |f: &str| flags.contains(&f);
    let mut s = String::new();
    for a in dev.apps() {
        let of = users.iter().filter(|u| a.users.contains(u));
        let uids: Vec<String> = of.map(|u| uid_of(&a, *u).to_string()).collect();
        if uids.is_empty() || has("-3") && a.system {
            continue;
        }
        s.push_str(&format!("package:{}", a.package));
        if has("--show-versioncode") {
            s.push_str(&format!(" versionCode:{}", a.version_code));
        }
        if has("-i") {
            s.push_str(&format!(
                "  installer={}",
                a.installer.as_deref().unwrap_or("null")
            ));
        }
        if has("-U") {
            s.push_str(&format!(" uid:{}", uids.join(",")));
        }
        s.push('\n');
    }
    FakeDevice::out(0, s, "")
}

/// `pm path` asks for the owner.
fn apk_paths(dev: &FakeDevice, pkgs: &[&str]) -> CmdOutput {
    let mut s = String::new();
    for p in pkgs {
        s.push_str(&format!("@pkg {p}\n"));
        if let Some(a) = dev.app(p).filter(|a| a.users.contains(&0)) {
            for (name, _) in a.apk_files() {
                s.push_str(&format!("package:{}/{name}\n", dev.folder_of(p)));
            }
        }
        s.push_str(&format!("@end {p}\n"));
    }
    FakeDevice::out(0, s, "")
}

fn stat_files(dev: &FakeDevice, paths: &[&str]) -> CmdOutput {
    let (mut out, mut err) = (String::new(), String::new());
    for p in paths {
        match dev.file(p) {
            Some((data, mtime)) => out.push_str(&format!("{} {mtime} {p}//\n", data.len())),
            None => err.push_str(&format!("stat: '{p}': No such file or directory\n")),
        }
    }
    FakeDevice::out(i32::from(!err.is_empty()), out, &err)
}

/// The runtime permissions of apps with one uid. phonehop grants to the owner only.
fn runtime_permissions(apps: &[&FakeApp], user: u32) -> String {
    let mut s = String::from("      runtime permissions:\n");
    let mut asked: Vec<&String> = apps.iter().flat_map(|a| &a.requested).collect();
    let mut seen = std::collections::BTreeSet::new();
    asked.retain(|p| seen.insert(*p));
    for p in asked {
        let granted = user == 0 && apps.iter().any(|a| a.granted.contains(p));
        s.push_str(&format!(
            "        {p}: granted={granted}, flags=[ USER_SENSITIVE_WHEN_GRANTED|USER_SENSITIVE_WHEN_DENIED ]\n"
        ));
    }
    s
}

fn dumpsys(dev: &FakeDevice, pkg: &str) -> CmdOutput {
    let Some(a) = dev.app(pkg) else {
        return FakeDevice::out(0, format!("Unable to find package: {pkg}\n"), "");
    };
    let splits: String = a.splits.iter().map(|s| format!(", {s}")).collect();
    let id = if dev.info.sdk >= 34 {
        "appId="
    } else {
        "userId="
    };
    let shared = a.shared_user.as_ref().map(|name| {
        format!(
            "    sharedUser=SharedUserSetting{{f00d {name}/{uid}}}\n",
            uid = a.uid
        )
    });
    let mut s = format!(
        "Activity Resolver Table:\n  Non-Data Actions:\n\nPackages:\n  Package [{p}] (f00d):\n    {id}{uid}\n{shared}    pkg=Package{{beef {p}}}\n    codePath={dir}\n    versionCode={vc} minSdk={min} targetSdk={target}\n    versionName={vn}\n    splits=[base{splits}]\n    installerPackageName={inst}\n    requested permissions:\n",
        p = a.package,
        uid = a.uid,
        shared = shared.unwrap_or_default(),
        dir = dev.folder_of(&a.package),
        vc = a.version_code,
        min = a.min_sdk,
        target = a.target_sdk,
        vn = a.version_name,
        inst = a.installer.as_deref().unwrap_or("null"),
    );
    for r in &a.requested {
        s.push_str(&format!("      {r}\n"));
    }
    s.push_str("    install permissions:\n      android.permission.INTERNET: granted=true\n");
    let users = dev.state.lock().unwrap().pkg.users();
    let apps = dev.apps(); // takes the lock itself
    for user in &users {
        let installed = a.users.contains(user);
        let inode = if installed { 4242 } else { 0 };
        s.push_str(&format!("    User {user}: ceDataInode={inode} installed={installed} hidden=false suspended=false stopped=false notLaunched=false enabled=0 instant=false virtual=false\n"));
        if a.shared_user.is_none() {
            s.push_str(&runtime_permissions(&[&a], *user));
        }
    }
    // Android prints the permissions of a shared user ID there, not with the app.
    if let Some(name) = &a.shared_user {
        s.push_str(&format!(
            "\nShared users:\n  SharedUser [{name}] (f00d):\n    {id}{}\n{}",
            a.uid,
            if dev.info.sdk >= 29 {
                "    Packages\n"
            } else {
                ""
            }
        ));
        let sharing: Vec<&FakeApp> = apps
            .iter()
            .filter(|other| other.shared_user == a.shared_user)
            .collect();
        for app in sharing.iter().filter(|_| dev.info.sdk >= 29) {
            s.push_str(&format!(
                "      PackageSetting{{f00d {}/{}}}\n",
                app.package, a.uid
            ));
        }
        for user in &users {
            s.push_str(&format!("    User {user}: \n"));
            s.push_str(&runtime_permissions(&sharing, *user));
        }
    }
    s.push_str(&format!("\nDexopt state:\n  [{}]\n", a.package));
    FakeDevice::out(0, s, "")
}

fn install_create(dev: &FakeDevice, flags: &[&str]) -> CmdOutput {
    let (user, flags) = take_user(flags);
    let mut s = Session {
        user,
        ..Session::default()
    };
    let mut i = 0;
    while i < flags.len() {
        match flags[i] {
            "-r" => {}
            "-S" => i += 1,
            "-i" => {
                i += 1;
                s.installer = flags.get(i).map(|x| x.to_string());
            }
            "--bypass-low-target-sdk-block" => s.bypass_low_target = true,
            other => return FakeDevice::out(1, "", &format!("Error: Unknown option {other}")),
        }
        i += 1;
    }
    let mut st = dev.state.lock().unwrap();
    st.pkg.next_session += 1;
    let id = 100 + st.pkg.next_session;
    st.pkg.sessions.insert(id, s);
    FakeDevice::out(0, format!("Success: created install session [{id}]\n"), "")
}

fn install_commit(dev: &FakeDevice, sid: &str) -> CmdOutput {
    let session = sid
        .parse::<u32>()
        .ok()
        .and_then(|id| dev.state.lock().unwrap().pkg.sessions.remove(&id));
    let Some(s) = session else {
        return fail("INSTALL_FAILED_INVALID_APK", "no such session");
    };
    let Some((_, base)) = s.files.iter().find(|(n, _)| n == "base.apk") else {
        return fail("INSTALL_FAILED_INVALID_APK", "base.apk missing");
    };
    let Ok(apk) = serde_json::from_slice::<ApkInfo>(base) else {
        return fail("INSTALL_PARSE_FAILED_NOT_APK", "not an APK");
    };
    let sdk = dev.info.sdk;
    let old = dev.app(&apk.package);
    if let Some(old) = &old {
        if old.signer != apk.signer {
            return fail(
                "INSTALL_FAILED_UPDATE_INCOMPATIBLE",
                &format!(
                    "Existing package {} signatures do not match newer version; ignoring!",
                    apk.package
                ),
            );
        }
        if old.version_code > apk.version_code {
            return fail("INSTALL_FAILED_VERSION_DOWNGRADE", "Downgrade detected");
        }
    }
    if apk.min_sdk > sdk {
        return fail(
            "INSTALL_FAILED_OLDER_SDK",
            &format!(
                "Requires newer sdk version #{} (current version is #{sdk})",
                apk.min_sdk
            ),
        );
    }
    if apk.target_sdk < 23 && sdk >= 34 && !s.bypass_low_target {
        return fail(
            "INSTALL_FAILED_DEPRECATED_SDK_VERSION",
            &format!(
                "App package must target at least SDK version 23, but found {}",
                apk.target_sdk
            ),
        );
    }
    let splits = s
        .files
        .iter()
        .filter_map(|(n, _)| n.strip_prefix("split_")?.strip_suffix(".apk"))
        .map(str::to_string)
        .collect();
    let mut users = match s.user {
        Some(user) => vec![user],
        None => dev.state.lock().unwrap().pkg.users(),
    };
    users.extend(old.iter().flat_map(|o| &o.users));
    users.sort();
    users.dedup();
    dev.install_app(FakeApp {
        package: apk.package,
        version_code: apk.version_code,
        version_name: apk.version_name,
        min_sdk: apk.min_sdk,
        target_sdk: apk.target_sdk,
        installer: s.installer,
        uid: 0,
        signer: apk.signer,
        requested: apk.requested,
        granted: old.map(|o| o.granted).unwrap_or_default(),
        splits,
        system: false,
        users,
        shared_user: apk.shared_user,
    });
    FakeDevice::out(0, "Success\n", "")
}

/// A live session: `Success`. A session that is gone (committed, failed, abandoned):
/// exit 255 and a Java exception on stderr, like API 37.
fn install_abandon(dev: &FakeDevice, sid: &str) -> CmdOutput {
    let gone = sid
        .parse::<u32>()
        .ok()
        .and_then(|id| dev.state.lock().unwrap().pkg.sessions.remove(&id))
        .is_none();
    if gone {
        return FakeDevice::out(
            255,
            "",
            &format!(
                "\nException occurred while executing 'install-abandon':\njava.lang.SecurityException: Caller has no access to session {sid}\n"
            ),
        );
    }
    FakeDevice::out(0, "Success\n", "")
}

/// What a Xiaomi phone answers to `pm grant` without "USB debugging (Security settings)".
const GRANT_REFUSED: &str = "java.lang.SecurityException: grantRuntimePermission: Neither user 2000 nor current process has android.permission.GRANT_RUNTIME_PERMISSIONS.";

/// GRANT_SCRIPT like API 37: a permission the app asks for is granted; any other one
/// also answers `@ok` but nothing is granted; an unknown package fails.
fn grant(dev: &FakeDevice, pkg: &str, perms: &[&str]) -> CmdOutput {
    let mut out = String::new();
    let mut st = dev.state.lock().unwrap();
    if st.faults.usb_security_off {
        for p in perms {
            out.push_str(&format!("@fail {p} {GRANT_REFUSED}\n"));
        }
        return FakeDevice::out(0, out + "@end\n", "");
    }
    let pkgs = &mut st.pkg;
    for p in perms {
        match pkgs.apps.get_mut(pkg) {
            Some(a) => {
                if a.requested.iter().any(|r| r == p) && !a.granted.iter().any(|g| g == p) {
                    a.granted.push(p.to_string());
                    let now = std::time::Instant::now();
                    pkgs.recent_grants
                        .push((pkg.to_string(), p.to_string(), now));
                }
                out.push_str(&format!("@ok {p}\n"));
            }
            None => out.push_str(&format!("@fail {p} Failure [package not found]\n")),
        }
    }
    FakeDevice::out(0, out + "@end\n", "")
}

pub(super) fn run(dev: &FakeDevice, _cmd: &Cmd, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        ["pm", "list", "packages", flags @ ..] => list_packages(dev, flags),
        ["sh", "-c", script, "sh", pkgs @ ..] if *script == APK_PATHS_SCRIPT => {
            apk_paths(dev, pkgs)
        }
        ["stat", "-c", STAT_FORMAT, paths @ ..] if !paths.is_empty() => stat_files(dev, paths),
        ["dumpsys", "package", pkg] => dumpsys(dev, pkg),
        ["pm", "install-create", flags @ ..] => install_create(dev, flags),
        ["pm", "install-commit", sid] => install_commit(dev, sid),
        ["pm", "install-abandon", sid] => install_abandon(dev, sid),
        ["sh", "-c", script, "sh", pkg, perms @ ..] if *script == GRANT_SCRIPT => {
            grant(dev, pkg, perms)
        }
        ["am", "force-stop", .., pkg] => force_stop(dev, pkg),
        ["stat", "-c", "%u %g", path] => {
            if !dev.exists(path) {
                FakeDevice::out(1, "", &format!("stat: '{path}': No such file or directory"))
            } else {
                let (u, g) = dev.owner(path).unwrap_or((0, 0));
                FakeDevice::out(0, format!("{u} {g}\n"), "")
            }
        }
        [
            "find",
            dir,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "!",
            how_cache,
            "cache",
            "!",
            how_code_cache,
            "code_cache",
            "!",
            "-name",
            "lib",
            "-exec",
            action @ ..,
            "{}",
            "+",
        ] if how_cache == how_code_cache && ["-name", "-iname"].contains(how_cache) => {
            find_replaceable(dev, dir, *how_cache == "-iname", action)
        }
        ["chown", owner, path] => match (parse_owner(owner), dev.exists(path)) {
            (Some(o), true) => {
                dev.state
                    .lock()
                    .unwrap()
                    .pkg
                    .owners
                    .insert(path.to_string(), o);
                FakeDevice::out(0, "", "")
            }
            _ => FakeDevice::out(1, "", "chown: bad owner or no such file"),
        },
        ["restorecon", "-RFD", dir] => {
            let paths = dev.paths_under(dir);
            let mut st = dev.state.lock().unwrap();
            for p in paths {
                let label = match st.pkg.owners.get(&p) {
                    _ if p.starts_with("/data/media/") => "u:object_r:media_rw_data_file:s0".into(),
                    Some((u, _)) if *u >= 10_000 => format!("u:object_r:app_data_file:s0:c{u}"),
                    _ => "u:object_r:system_data_file:s0".to_string(),
                };
                st.pkg.labels.insert(p, label);
            }
            // Like toybox: the file contexts it loaded, on stderr.
            FakeDevice::out(0, "", "SELinux: Loaded file context from:\n")
        }
        _ => return None,
    };
    Some(out)
}

/// The keyboard Android falls back to.
const SYSTEM_KEYBOARD: &str = "com.android.inputmethod.latin/.LatinIME";

/// Like Android: a stopped app's keyboard is no longer the default one, and its
/// accessibility services are switched off (InputMethodManagerService and
/// AccessibilityManagerService react to the stop).
fn force_stop(dev: &FakeDevice, pkg: &str) -> CmdOutput {
    let of_app = |component: &str| component.split('/').next() == Some(pkg);
    if dev
        .setting("secure", "default_input_method")
        .is_some_and(|ime| of_app(&ime))
    {
        dev.set_setting("secure", "default_input_method", SYSTEM_KEYBOARD);
    }
    if let Some(on) = dev.setting("secure", "enabled_accessibility_services") {
        let left: Vec<&str> = on.split(':').filter(|c| !of_app(c)).collect();
        if left.len() != on.split(':').count() {
            dev.set_setting("secure", "enabled_accessibility_services", &left.join(":"));
            if left.is_empty() {
                dev.set_setting("secure", "accessibility_enabled", "0");
            }
        }
    }
    FakeDevice::out(0, "", "")
}

/// `<uid>:<gid>`, numbers or the names phonehop uses (`system`, `root`).
fn parse_owner(owner: &str) -> Option<(u32, u32)> {
    let id = |s: &str| match s {
        "root" => Some(0),
        "system" => Some(1000),
        n => n.parse().ok(),
    };
    let (u, g) = owner.split_once(':')?;
    Some((id(u)?, id(g)?))
}

/// `find <dir> -mindepth 1 -maxdepth 1 ! -name cache ! -name code_cache ! -name lib -exec
/// <action> {} +`: the other children of `dir`, each with everything below it. `any_case`: the
/// caches are named with `-iname`.
fn find_replaceable(dev: &FakeDevice, dir: &str, any_case: bool, action: &[&str]) -> CmdOutput {
    if !dev.exists(dir) {
        return FakeDevice::out(1, "", &format!("find: {dir}: No such file or directory"));
    }
    let prefix = format!("{dir}/");
    let is_cache = |name: &str| {
        let name = if any_case {
            name.to_ascii_lowercase()
        } else {
            name.into()
        };
        ["cache", "code_cache"].contains(&name.as_str())
    };
    let children: Vec<String> = dev
        .paths_under(dir)
        .into_iter()
        .filter(|p| {
            p.strip_prefix(&prefix)
                .is_some_and(|rest| !rest.contains('/') && !is_cache(rest) && rest != "lib")
        })
        .collect();
    match action {
        ["rm", "-rf"] => {
            for c in &children {
                dev.remove_tree(c);
                let below = format!("{c}/");
                let mut st = dev.state.lock().unwrap();
                st.pkg
                    .owners
                    .retain(|p, _| p != c && !p.starts_with(&below));
                st.pkg
                    .labels
                    .retain(|p, _| p != c && !p.starts_with(&below));
            }
        }
        ["chown", "-R", owner] => {
            let Some(o) = parse_owner(owner) else {
                return FakeDevice::out(1, "", "chown: bad owner");
            };
            for c in &children {
                for p in dev.paths_under(c) {
                    dev.state.lock().unwrap().pkg.owners.insert(p, o);
                }
            }
        }
        ["du", "-s", "-k"] => {
            let du = Cmd::new("du").args(["-s", "-k"]).args(children);
            return crate::device::Device::run(dev, &du)
                .unwrap_or_else(|_| FakeDevice::out(1, "", ""));
        }
        _ => return FakeDevice::out(127, "", "fake: unknown find action"),
    }
    FakeDevice::out(0, "", "")
}

/// After root's `mkdir -p` in the storage view of an app's data/obb folder, the real folder
/// exists under /data/media. Android 11+ (tried 2026-12-21): owned by root with group
/// ext_data_rw (1078) / ext_obb_rw (1079). Android ≤ 10 (sdcardfs): media_rw (1023).
/// A folder that already existed keeps its owner.
pub(super) fn after_mkdir(dev: &FakeDevice, dir: &str) {
    let view = |kind: &str| {
        dir.strip_prefix(&format!("{}/Android/{kind}/", crate::device::STORAGE_ROOT))
            .filter(|p| !p.is_empty() && !p.contains('/'))
    };
    let sdcardfs = dev.info.sdk <= 29;
    let shared_obb = dev.info.sdk <= 28 || dev.state.lock().unwrap().faults.shared_obb;
    let (lower, gid) = match (view("data"), view("obb")) {
        (Some(p), _) => (format!("/data/media/0/Android/data/{p}"), 1078),
        // One folder for all users. Android 10 stopped that (`unshared_obb` in its
        // sdcard.cpp; seen on an emulator), except on a kernel that is too old for it.
        (_, Some(p)) if shared_obb => (format!("/data/media/obb/{p}"), 1079),
        (_, Some(p)) => (format!("/data/media/0/Android/obb/{p}"), 1079),
        _ => return,
    };
    if dev.exists(&lower) {
        return;
    }
    dev.put_dir(&lower, 0);
    let owner = if sdcardfs { (1023, 1023) } else { (0, gid) };
    dev.state.lock().unwrap().pkg.owners.insert(lower, owner);
}

struct InstallWrite {
    dev: FakeDevice,
    session: u32,
    name: String,
    size: u64,
    buf: Vec<u8>,
    stops: Option<String>,
    /// See `Cmd::confirmed`.
    confirmed: bool,
    /// See `FakeDevice::lose_next_install_write_after`.
    lost_after: Option<usize>,
}

impl Write for InstallWrite {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.stops.is_some() {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let room = self
            .lost_after
            .map_or(b.len(), |n| n.saturating_sub(self.buf.len()));
        self.buf.extend_from_slice(&b[..room.min(b.len())]);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for InstallWrite {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        let InstallWrite {
            dev,
            session,
            name,
            size,
            buf,
            stops,
            confirmed,
            lost_after,
        } = *self;
        if let Some(answer) = stops {
            return Ok(FakeDevice::out(1, answer, ""));
        }
        if lost_after.is_some() {
            return Ok(FakeDevice::out(0, "", "")); // pm's answer is lost with the phone
        }
        if buf.len() as u64 != size {
            return Ok(FakeDevice::out(
                1,
                format!("Failure: got {} of {size} bytes\n", buf.len()),
                "",
            ));
        }
        let mut st = dev.state.lock().unwrap();
        let Some(s) = st.pkg.sessions.get_mut(&session) else {
            return Ok(fail("INSTALL_FAILED_INVALID_APK", "no such session"));
        };
        s.files.push((name, buf));
        let ok = if confirmed { "@ok\n" } else { "" };
        Ok(FakeDevice::out(
            0,
            format!("Success: streamed {size} bytes\n{ok}"),
            "",
        ))
    }
}

/// `pm install-write -S <n> <session> <name> -`: the APK arrives on stdin.
pub(super) fn write_stream(
    dev: &FakeDevice,
    a: &[&str],
    confirmed: bool,
) -> Option<Box<dyn SinkStream>> {
    match a {
        ["pm", "install-write", "-S", size, sid, name, "-"] => {
            let faults = &mut dev.state.lock().unwrap().faults;
            let (stops, lost_after) = (
                faults.write_stops.take(),
                faults.install_write_lost_after.take(),
            );
            Some(Box::new(InstallWrite {
                dev: dev.clone(),
                session: sid.parse().ok()?,
                name: name.to_string(),
                size: size.parse().ok()?,
                buf: Vec::new(),
                stops,
                confirmed,
                lost_after,
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;
    use std::io::{Read, Write};

    fn pm(d: &FakeDevice, args: &[&str]) -> CmdOutput {
        d.run(&Cmd::new("pm").args(args.iter().copied())).unwrap()
    }

    fn session_install(d: &FakeDevice, app: &FakeApp, create: &[&str]) -> CmdOutput {
        let mut args = vec!["install-create"];
        args.extend_from_slice(create);
        let out = pm(d, &args).text();
        let id = out
            .split_once('[')
            .unwrap()
            .1
            .split_once(']')
            .unwrap()
            .0
            .to_string();
        for (name, data) in app.apk_files() {
            let size = data.len().to_string();
            let mut w = d
                .write_stream(&Cmd::new("pm").args(["install-write", "-S", &size, &id, &name, "-"]))
                .unwrap();
            w.write_all(&data).unwrap();
            assert_eq!(w.finish().unwrap().code, 0);
        }
        pm(d, &["install-commit", &id])
    }

    #[test]
    fn lists_installed_apps_like_pm() {
        let d = FakeDevice::android(34);
        d.install_app(
            FakeApp::new("com.example.chat", 7)
                .from_store("com.android.vending")
                .with_split("config.de"),
        );
        let mut store = FakeApp::new("com.android.vending", 1);
        store.system = true;
        d.install_app(store);
        let out = pm(
            &d,
            &["list", "packages", "-3", "-i", "-U", "--show-versioncode"],
        )
        .text();
        assert_eq!(
            out,
            "package:com.example.chat versionCode:7  installer=com.android.vending uid:10101\n"
        );
        let all = pm(&d, &["list", "packages", "--show-versioncode"]).text();
        assert!(
            all.contains("package:com.android.vending versionCode:1\n"),
            "{all}"
        );
        let paths = d
            .run(&Cmd::new("sh").args(["-c", APK_PATHS_SCRIPT, "sh", "com.example.chat", "x.y"]))
            .unwrap()
            .text();
        let dir = apk_dir("com.example.chat");
        assert_eq!(
            paths,
            format!(
                "@pkg com.example.chat\npackage:{dir}/base.apk\npackage:{dir}/split_config.de.apk\n@end com.example.chat\n@pkg x.y\n@end x.y\n"
            )
        );
        let st = d
            .run(&Cmd::new("stat").args(["-c", STAT_FORMAT, &format!("{dir}/base.apk")]))
            .unwrap();
        assert!(
            st.text()
                .ends_with(&format!(" 1700000000 {dir}/base.apk//\n")),
            "{}",
            st.text()
        );
        assert_eq!(d.owner("/data/data/com.example.chat"), Some((10101, 10101)));
    }

    /// An app of the phone's owner, one of both users, one of the second user alone.
    fn phone_with_users(sdk: u32) -> FakeDevice {
        let d = FakeDevice::android(sdk);
        d.add_user(10);
        d.install_app(FakeApp::new("com.own", 1));
        d.install_app(FakeApp::new("com.both", 2).for_users(&[0, 10]));
        d.install_app(FakeApp::new("com.work", 3).for_users(&[10]));
        d
    }

    #[test]
    fn a_list_without_a_user_is_for_everyone_from_android_13_on() {
        let list = |sdk: u32, user: &[&str]| {
            let args = [&["list", "packages", "-U"], user].concat();
            pm(&phone_with_users(sdk), &args).text()
        };
        let owner = "package:com.both uid:10102\npackage:com.own uid:10101\n";
        let everyone = "package:com.both uid:10102,1010102\npackage:com.own uid:10101\npackage:com.work uid:1010103\n";
        assert_eq!(list(31, &[]), owner);
        assert_eq!(list(33, &[]), everyone);
        assert_eq!(list(34, &[]), everyone);
        assert_eq!(list(34, &["--user", "0"]), owner);
        assert_eq!(
            list(31, &["--user", "10"]),
            "package:com.both uid:1010102\npackage:com.work uid:1010103\n"
        );
    }

    #[test]
    fn a_private_user_makes_the_list_for_everyone_fail() {
        for sdk in [31, 33, 34] {
            let d = FakeDevice::android(sdk);
            d.install_app(FakeApp::new("com.own", 1));
            d.add_private_user(150);
            let out = pm(&d, &["list", "packages", "-3"]);
            assert_eq!(out.code, if sdk >= 33 { 255 } else { 0 }, "{sdk}");
            if sdk >= 33 {
                assert_eq!(out.text(), "");
                assert!(out.stderr.contains(
                    "java.lang.SecurityException: Shell does not have permission to access user 150"
                ));
            }
            let out = pm(&d, &["list", "packages", "-3", "--user", "0"]);
            assert_eq!(out.text(), "package:com.own\n");
        }
    }

    #[test]
    fn an_app_of_another_user_has_no_path_and_no_data_here() {
        let d = phone_with_users(34);
        let cmd = Cmd::new("sh").args(["-c", APK_PATHS_SCRIPT, "sh", "com.work", "com.own"]);
        let own = apk_dir("com.own");
        assert_eq!(
            d.run(&cmd).unwrap().text(),
            format!(
                "@pkg com.work\n@end com.work\n@pkg com.own\npackage:{own}/base.apk\n@end com.own\n"
            )
        );
        assert!(!d.exists("/data/data/com.work"));
        let dump = d
            .run(&Cmd::new("dumpsys").args(["package", "com.work"]))
            .unwrap()
            .text();
        assert!(
            dump.contains("User 0: ceDataInode=0 installed=false"),
            "{dump}"
        );
        assert!(
            dump.contains("User 10: ceDataInode=4242 installed=true"),
            "{dump}"
        );
    }

    #[test]
    fn an_install_without_a_user_is_for_everyone() {
        for (flags, users) in [
            (&["-r"][..], vec![0, 10]),
            (&["-r", "--user", "0"][..], vec![0]),
        ] {
            let d = phone_with_users(34);
            session_install(&d, &FakeApp::new("com.new", 1), flags);
            assert_eq!(d.app("com.new").unwrap().users, users);
        }
        // An update keeps the users that had it.
        let d = phone_with_users(34);
        session_install(&d, &FakeApp::new("com.work", 4), &["-r", "--user", "0"]);
        assert_eq!(d.app("com.work").unwrap().users, [0, 10]);
    }

    #[test]
    fn apps_that_share_a_user_id_share_their_permissions() {
        let d = FakeDevice::android(34);
        let one = FakeApp::new("com.one", 1)
            .granted_now(&["android.permission.CAMERA"])
            .sharing_user("com.shared");
        let two = FakeApp::new("com.two", 1).sharing_user("com.shared");
        let (one, two) = (d.install_app(one), d.install_app(two));
        assert_eq!(one.uid, two.uid);
        let dump = d
            .run(&Cmd::new("dumpsys").args(["package", "com.two"]))
            .unwrap()
            .text();
        let (package, shared) = dump.split_once("Shared users:\n").unwrap();
        assert!(package.contains(&format!(
            "sharedUser=SharedUserSetting{{f00d com.shared/{}}}",
            two.uid
        )));
        assert!(!package.contains("runtime permissions:"), "{package}");
        assert!(shared.starts_with("  SharedUser [com.shared] (f00d):\n"));
        assert!(shared.contains(
            "    User 0: \n      runtime permissions:\n        android.permission.CAMERA: granted=true"
        ), "{shared}");
    }

    #[test]
    fn obb_files_are_shared_by_all_users_up_to_android_9_only() {
        for (sdk, lower) in [
            (28, "/data/media/obb/com.x"),
            (29, "/data/media/0/Android/obb/com.x"),
            (30, "/data/media/0/Android/obb/com.x"),
        ] {
            let d = FakeDevice::android(sdk);
            let view = format!("{}/Android/obb/com.x", crate::device::STORAGE_ROOT);
            d.run(&Cmd::new("mkdir").args(["-p", &view])).unwrap();
            for place in ["/data/media/obb/com.x", "/data/media/0/Android/obb/com.x"] {
                assert_eq!(d.exists(place), place == lower, "{sdk} {place}");
            }
        }
    }

    #[test]
    fn android_14_calls_the_uid_of_an_app_app_id() {
        for (sdk, id, lists_packages) in [
            (28, "userId=", false),
            (29, "userId=", true),
            (33, "userId=", true),
            (34, "appId=", true),
        ] {
            let d = FakeDevice::android(sdk);
            let app = d.install_app(FakeApp::new("com.one", 1).sharing_user("com.shared"));
            let dump = d
                .run(&Cmd::new("dumpsys").args(["package", "com.one"]))
                .unwrap()
                .text();
            let line = format!("    {id}{}\n", app.uid);
            assert_eq!(dump.matches(&line).count(), 2, "{sdk}: {dump}");
            assert_eq!(dump.contains("    Packages\n"), lists_packages, "{sdk}");
        }
    }

    #[test]
    fn a_session_install_keeps_installer_splits_and_grants() {
        let d = FakeDevice::android(34);
        let app = FakeApp::new("com.example.chat", 7)
            .with_split("config.de")
            .requesting(&["android.permission.CAMERA"]);
        let out = session_install(&d, &app, &["-r", "-S", "100", "-i", "com.android.vending"]);
        assert_eq!((out.code, out.text().as_str()), (0, "Success\n"));
        let got = d.app("com.example.chat").unwrap();
        assert_eq!(got.version_code, 7);
        assert_eq!(got.installer.as_deref(), Some("com.android.vending"));
        assert_eq!(got.splits, vec!["config.de".to_string()]);
        assert!(got.granted.is_empty());
        let dump = d
            .run(&Cmd::new("dumpsys").args(["package", "com.example.chat"]))
            .unwrap()
            .text();
        assert!(
            dump.contains("installerPackageName=com.android.vending"),
            "{dump}"
        );
        assert!(
            dump.contains("android.permission.CAMERA: granted=false"),
            "{dump}"
        );
        assert_eq!(d.open_sessions(), 0);
    }

    /// Like API 37 (tried 2026-12-21): a refused commit prints `Failure [...]` on stdout
    /// with exit 1 and nothing on stderr.
    #[test]
    fn commit_refuses_like_android() {
        let d = FakeDevice::android(34);
        d.install_app(FakeApp::new("com.example.chat", 7));
        let other = FakeApp::new("com.example.chat", 8).signed_by("someone-else");
        let e = session_install(&d, &other, &["-r"]);
        assert_eq!(e.code, 1);
        assert!(e.stderr.is_empty(), "{}", e.stderr);
        assert!(
            e.text()
                .starts_with("Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: "),
            "{}",
            e.text()
        );
        let e = session_install(&d, &FakeApp::new("com.example.chat", 6), &["-r"]);
        assert!(
            e.text().contains("INSTALL_FAILED_VERSION_DOWNGRADE"),
            "{}",
            e.text()
        );
        let mut newer = FakeApp::new("org.example.new", 1);
        newer.min_sdk = 35;
        let e = session_install(&d, &newer, &["-r"]);
        assert!(
            e.text().contains("INSTALL_FAILED_OLDER_SDK"),
            "{}",
            e.text()
        );
        let mut old = FakeApp::new("org.example.old", 1);
        old.target_sdk = 19;
        let e = session_install(&d, &old, &["-r"]);
        assert!(
            e.text().contains("INSTALL_FAILED_DEPRECATED_SDK_VERSION"),
            "{}",
            e.text()
        );
        assert_eq!(
            session_install(&d, &old, &["-r", "--bypass-low-target-sdk-block"]).code,
            0
        );
        let id = pm(&d, &["install-create", "-r"]).text();
        assert_eq!(d.open_sessions(), 1, "{id}");
        let id = id
            .split_once('[')
            .unwrap()
            .1
            .split_once(']')
            .unwrap()
            .0
            .to_string();
        assert_eq!(pm(&d, &["install-abandon", &id]).code, 0);
        assert_eq!(d.open_sessions(), 0);
        // A session that is gone (committed, failed or abandoned): like the phone.
        let gone = pm(&d, &["install-abandon", &id]);
        assert_eq!(gone.code, 255);
        assert!(
            gone.stderr
                .contains("java.lang.SecurityException: Caller has no access to session"),
            "{}",
            gone.stderr
        );
    }

    #[test]
    fn tars_an_apk_folder_by_names() {
        let d = FakeDevice::android(34);
        let app = d.install_app(FakeApp::new("com.example.chat", 7).with_split("config.de"));
        let dir = apk_dir("com.example.chat");
        let mut s = d
            .read_stream(&Cmd::new("tar").args([
                "-c",
                "-f",
                "-",
                "-C",
                &dir,
                "base.apk",
                "split_config.de.apk",
            ]))
            .unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        assert_eq!(s.finish().unwrap().code, 0);
        let mut ar = tar::Archive::new(bytes.as_slice());
        let mut got = Vec::new();
        for e in ar.entries().unwrap() {
            let mut e = e.unwrap();
            let mut data = Vec::new();
            e.read_to_end(&mut data).unwrap();
            got.push((e.path().unwrap().to_string_lossy().to_string(), data));
        }
        assert_eq!(got, app.apk_files());
    }
}
