//! Fake phone: installed apps and the package manager, as `category::apps` calls them.

use std::collections::BTreeMap;
use std::io::Write;

use serde::{Deserialize, Serialize};

use super::FakeDevice;
use crate::Result;
use crate::category::permissions::GRANT_SCRIPT;
use crate::device::cmd::Cmd;
use crate::device::packages::APK_PATHS_SCRIPT;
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
        }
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
    /// See `FakeDevice::grants_written_after`.
    grant_write_delay: Option<std::time::Duration>,
    write_stops: Option<String>,
    commit_takes: std::time::Duration,
    commit_lost: bool,
    recent_grants: Vec<(String, String, std::time::Instant)>,
}

impl PkgState {
    /// `stop` kills the framework without writing what it holds only in memory: grants
    /// younger than the write delay are lost.
    pub(super) fn drop_unwritten_grants(&mut self) {
        let Some(delay) = self.grant_write_delay else {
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
    files: Vec<(String, Vec<u8>)>,
}

impl FakeDevice {
    /// The package manager writes a grant to disk `delay` after it is made, and `stop`
    /// loses grants not written yet (API 31 on CI, API 37 emulator, 2026-12-22: a restart
    /// a few seconds after `pm grant` left the app with no granted permission).
    pub fn grants_written_after(&self, delay: std::time::Duration) {
        self.state.lock().unwrap().pkg.grant_write_delay = Some(delay);
    }

    /// Every `install-commit` answers only after `time`, like a phone that asks its user.
    pub fn install_commits_take(&self, time: std::time::Duration) {
        self.state.lock().unwrap().pkg.commit_takes = time;
    }

    /// The phone is lost while the next `install-commit` runs, after its time.
    pub fn lose_next_install_commit(&self) {
        self.state.lock().unwrap().pkg.commit_lost = true;
    }

    /// The wait of an `install-commit`, without holding the state's lock.
    pub(super) fn commit_wait(&self) -> Result<()> {
        let (takes, lost) = {
            let mut st = self.state.lock().unwrap();
            (st.pkg.commit_takes, std::mem::take(&mut st.pkg.commit_lost))
        };
        std::thread::sleep(takes);
        if lost {
            return Err(crate::Error::DeviceGone(self.info.serial.clone()));
        }
        Ok(())
    }

    /// The next `install-write` stops reading at once and answers this.
    pub fn stop_next_install_write(&self, answer: &str) {
        self.state.lock().unwrap().pkg.write_stops = Some(answer.into());
    }

    /// Installs `app` as if from a store (test setup and the end of a fake install):
    /// APK files, data folders owned by its uid, a uid kept across updates.
    pub fn install_app(&self, mut app: FakeApp) -> FakeApp {
        let uid = {
            let mut st = self.state.lock().unwrap();
            let p = &mut st.pkg;
            match p.apps.get(&app.package) {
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
        self.state.lock().unwrap().pkg.apps.remove(package);
        for d in [
            apk_dir(package),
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

fn list_packages(dev: &FakeDevice, flags: &[&str]) -> CmdOutput {
    if flags
        .iter()
        .any(|f| !matches!(*f, "-3" | "-i" | "-U" | "--show-versioncode"))
    {
        return FakeDevice::out(1, "", "fake: unknown pm list flag");
    }
    let has = |f: &str| flags.contains(&f);
    let mut s = String::new();
    for a in dev.apps() {
        if has("-3") && a.system {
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
            s.push_str(&format!(" uid:{}", a.uid));
        }
        s.push('\n');
    }
    FakeDevice::out(0, s, "")
}

fn apk_paths(dev: &FakeDevice, pkgs: &[&str]) -> CmdOutput {
    let mut s = String::new();
    for p in pkgs {
        s.push_str(&format!("@pkg {p}\n"));
        if let Some(a) = dev.app(p) {
            for (name, _) in a.apk_files() {
                s.push_str(&format!("package:{}/{name}\n", apk_dir(p)));
            }
        }
    }
    FakeDevice::out(0, s, "")
}

fn stat_files(dev: &FakeDevice, paths: &[&str]) -> CmdOutput {
    let (mut out, mut err) = (String::new(), String::new());
    for p in paths {
        match dev.file(p) {
            Some((data, mtime)) => out.push_str(&format!("{} {mtime} {p}\n", data.len())),
            None => err.push_str(&format!("stat: '{p}': No such file or directory\n")),
        }
    }
    FakeDevice::out(i32::from(!err.is_empty()), out, &err)
}

fn dumpsys(dev: &FakeDevice, pkg: &str) -> CmdOutput {
    let Some(a) = dev.app(pkg) else {
        return FakeDevice::out(0, format!("Unable to find package: {pkg}\n"), "");
    };
    let splits: String = a.splits.iter().map(|s| format!(", {s}")).collect();
    let mut s = format!(
        "Activity Resolver Table:\n  Non-Data Actions:\n\nPackages:\n  Package [{p}] (f00d):\n    userId={uid}\n    pkg=Package{{beef {p}}}\n    codePath={dir}\n    versionCode={vc} minSdk={min} targetSdk={target}\n    versionName={vn}\n    splits=[base{splits}]\n    installerPackageName={inst}\n    requested permissions:\n",
        p = a.package,
        uid = a.uid,
        dir = apk_dir(&a.package),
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
    s.push_str("    User 0: ceDataInode=4242 installed=true hidden=false suspended=false stopped=false notLaunched=false enabled=0 instant=false virtual=false\n");
    s.push_str("      runtime permissions:\n");
    for r in &a.requested {
        let g = a.granted.contains(r);
        s.push_str(&format!(
            "        {r}: granted={g}, flags=[ USER_SENSITIVE_WHEN_GRANTED|USER_SENSITIVE_WHEN_DENIED ]\n"
        ));
    }
    s.push_str(&format!("\nDexopt state:\n  [{}]\n", a.package));
    FakeDevice::out(0, s, "")
}

fn install_create(dev: &FakeDevice, flags: &[&str]) -> CmdOutput {
    let mut s = Session::default();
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

/// GRANT_SCRIPT like API 37: a permission the app asks for is granted; any other one
/// also answers `@ok` but nothing is granted; an unknown package fails.
fn grant(dev: &FakeDevice, pkg: &str, perms: &[&str]) -> CmdOutput {
    let mut out = String::new();
    let mut st = dev.state.lock().unwrap();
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
    FakeDevice::out(0, out, "")
}

pub(super) fn run(dev: &FakeDevice, _cmd: &Cmd, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        ["pm", "list", "packages", flags @ ..] => list_packages(dev, flags),
        ["sh", "-c", script, "sh", pkgs @ ..] if *script == APK_PATHS_SCRIPT => {
            apk_paths(dev, pkgs)
        }
        ["stat", "-c", "%s %Y %n", paths @ ..] if !paths.is_empty() => stat_files(dev, paths),
        ["dumpsys", "package", pkg] => dumpsys(dev, pkg),
        ["pm", "install-create", flags @ ..] => install_create(dev, flags),
        ["pm", "install-commit", sid] => install_commit(dev, sid),
        ["pm", "install-abandon", sid] => install_abandon(dev, sid),
        ["sh", "-c", script, "sh", pkg, perms @ ..] if *script == GRANT_SCRIPT => {
            grant(dev, pkg, perms)
        }
        ["am", "force-stop", _] => FakeDevice::out(0, "", ""),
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
            "-name",
            "cache",
            "!",
            "-name",
            "code_cache",
            "!",
            "-name",
            "lib",
            "-exec",
            action @ ..,
            "{}",
            "+",
        ] => find_replaceable(dev, dir, action),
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
/// <action> {} +`: the children of `dir` outside NEVER_TOUCHED, each with everything below it.
fn find_replaceable(dev: &FakeDevice, dir: &str, action: &[&str]) -> CmdOutput {
    if !dev.exists(dir) {
        return FakeDevice::out(1, "", &format!("find: {dir}: No such file or directory"));
    }
    let prefix = format!("{dir}/");
    let children: Vec<String> = dev
        .paths_under(dir)
        .into_iter()
        .filter(|p| {
            p.strip_prefix(&prefix).is_some_and(|rest| {
                !rest.contains('/') && !["cache", "code_cache", "lib"].contains(&rest)
            })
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
/// exists under /data/media. Android 11+ (spike 2026-12-21): owned by root with group
/// ext_data_rw (1078) / ext_obb_rw (1079). Android ≤ 10 (sdcardfs): media_rw (1023).
/// A folder that already existed keeps its owner.
pub(super) fn after_mkdir(dev: &FakeDevice, dir: &str) {
    let view = |kind: &str| {
        dir.strip_prefix(&format!("{}/Android/{kind}/", crate::device::STORAGE_ROOT))
            .filter(|p| !p.is_empty() && !p.contains('/'))
    };
    let sdcardfs = dev.info.sdk <= 29;
    let (lower, gid) = match (view("data"), view("obb")) {
        (Some(p), _) => (format!("/data/media/0/Android/data/{p}"), 1078),
        (_, Some(p)) if sdcardfs => (format!("/data/media/obb/{p}"), 1079),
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
}

impl Write for InstallWrite {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.stops.is_some() {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.buf.extend_from_slice(b);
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
        } = *self;
        if let Some(answer) = stops {
            return Ok(FakeDevice::out(1, answer, ""));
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
        Ok(FakeDevice::out(
            0,
            format!("Success: streamed {size} bytes\n"),
            "",
        ))
    }
}

/// `pm install-write -S <n> <session> <name> -`: the APK arrives on stdin.
pub(super) fn write_stream(dev: &FakeDevice, a: &[&str]) -> Option<Box<dyn SinkStream>> {
    match a {
        ["pm", "install-write", "-S", size, sid, name, "-"] => Some(Box::new(InstallWrite {
            dev: dev.clone(),
            session: sid.parse().ok()?,
            name: name.to_string(),
            size: size.parse().ok()?,
            buf: Vec::new(),
            stops: dev.state.lock().unwrap().pkg.write_stops.take(),
        })),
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
                "@pkg com.example.chat\npackage:{dir}/base.apk\npackage:{dir}/split_config.de.apk\n@pkg x.y\n"
            )
        );
        let st = d
            .run(&Cmd::new("stat").args(["-c", "%s %Y %n", &format!("{dir}/base.apk")]))
            .unwrap();
        assert!(
            st.text()
                .ends_with(&format!(" 1700000000 {dir}/base.apk\n")),
            "{}",
            st.text()
        );
        assert_eq!(d.owner("/data/data/com.example.chat"), Some((10101, 10101)));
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

    /// Like API 37 (spike 2026-12-21): a refused commit prints `Failure [...]` on stdout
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
