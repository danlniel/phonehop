//! Apps (spec §8.6): listing, APK backup, install sessions, Play Protect pause.

/// `pm path` for many packages in one adb call; packages are the positional arguments.
pub const APK_PATHS_SCRIPT: &str = "for p in \"$@\"; do echo \"@pkg $p\"; pm path \"$p\"; done";

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use crate::category::shared_storage::Counting;
use crate::device::cmd::Cmd;
use crate::device::parse::{FileStat, parse_stat_listing};
use crate::device::{CmdOutput, Device};
use crate::format::part::{EntryKind, EntryMeta, PartSeriesWriter, open_part, verify_checksum};
use crate::format::{AppRecord, PartInfo, Password, valid_package};
use crate::journal::{Change, Journal, get_setting, put_setting, undo_now};
use crate::{Error, Result};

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

/// The `Package [<pkg>]` block of `dumpsys package <pkg>`.
pub fn parse_dumpsys_package(out: &str, package: &str) -> Result<PackageDetails> {
    let header = format!("Package [{package}]");
    let mut lines = out
        .lines()
        .skip_while(|l| !l.trim_start().starts_with(&header));
    let first = lines
        .next()
        .ok_or_else(|| Error::Parse(format!("dumpsys package has no {header}")))?;
    let indent = first.len() - first.trim_start().len();
    let mut d = PackageDetails::default();
    let (mut user0, mut list) = (false, None::<(List, usize)>);
    for l in lines {
        let t = l.trim_end_matches('\r').trim_start();
        if t.is_empty() {
            continue;
        }
        let ind = l.len() - l.trim_start().len();
        if ind <= indent {
            break; // the next package or section
        }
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
    Ok(d)
}

/// An app on the phone with its APK files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneApp {
    pub listed: ListedApp,
    pub apks: Vec<FileStat>,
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

fn list(dev: &dyn Device, flags: &[&str]) -> Result<Vec<ListedApp>> {
    let cmd = Cmd::new("pm")
        .args(["list", "packages"])
        .args(flags.iter().copied());
    Ok(parse_list_packages(&dev.run(&cmd)?.check(&cmd)?.text()))
}

/// Third-party apps of user 0 with their APK files, sorted by package (spec §8.6 listing).
pub fn list_apps(dev: &dyn Device) -> Result<Vec<PhoneApp>> {
    let listed = list(dev, &["-3", "-i", "-U", "--show-versioncode"])?;
    let names: Vec<String> = listed.iter().map(|a| a.package.clone()).collect();
    let mut paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for chunk in names.chunks(PKG_BATCH) {
        let cmd = Cmd::new("sh")
            .args(["-c", APK_PATHS_SCRIPT, "sh"])
            .args(chunk.iter().cloned());
        paths.extend(parse_apk_paths(&dev.run(&cmd)?.text()));
    }
    let all: Vec<String> = paths.values().flatten().cloned().collect();
    let mut stats: BTreeMap<String, FileStat> = BTreeMap::new();
    for chunk in chunk_args(&all, ARGS_BATCH_BYTES) {
        let cmd = Cmd::new("stat")
            .args(["-c", "%s %Y %n"])
            .args(chunk.iter().cloned());
        for s in parse_stat_listing(&dev.run(&cmd)?.text()) {
            stats.insert(s.path.clone(), s);
        }
    }
    let mut apps: Vec<PhoneApp> = listed
        .into_iter()
        .map(|l| {
            let apks = paths
                .get(&l.package)
                .map(|ps| ps.iter().filter_map(|p| stats.get(p).cloned()).collect())
                .unwrap_or_default();
            PhoneApp { listed: l, apks }
        })
        .collect();
    apps.sort_by(|a, b| a.listed.package.cmp(&b.listed.package));
    Ok(apps)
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

pub fn package_details(dev: &dyn Device, package: &str) -> Result<PackageDetails> {
    let cmd = Cmd::new("dumpsys").args(["package", package]);
    parse_dumpsys_package(&dev.run(&cmd)?.check(&cmd)?.text(), package)
}

/// `--apps com.a,com.b`.
pub fn parse_app_list(list: &str) -> Result<Vec<String>> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if valid_package(s) {
                Ok(s.to_string())
            } else {
                Err(Error::Usage(format!(
                    "`{s}` is not an app package name (like com.example.chat)"
                )))
            }
        })
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ApkStats {
    pub files: u64,
    pub bytes: u64,
    /// File names in the order they went into the backup (`base.apk` first).
    pub names: Vec<String>,
    pub warnings: Vec<String>,
}

fn copy_apks<R: Read>(
    src: R,
    names: &[String],
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<ApkStats> {
    let mut stats = ApkStats::default();
    let mut ar = tar::Archive::new(src);
    for entry in ar.entries()? {
        let mut e = entry?;
        let name = e
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        let regular = matches!(
            e.header().entry_type(),
            tar::EntryType::Regular | tar::EntryType::Continuous
        );
        if !regular || !names.contains(&name) {
            stats
                .warnings
                .push(format!("skipped unexpected entry {name}"));
            continue;
        }
        let size = e.size();
        let meta = EntryMeta {
            path: name.clone(),
            mtime: e.header().mtime().unwrap_or(0),
            mode: 0o644,
            kind: EntryKind::File { size },
        };
        let mut counted = Counting {
            inner: &mut e,
            progress: &mut *progress,
        };
        writer.append(&meta, &mut counted)?;
        stats.files += 1;
        stats.bytes += size;
        stats.names.push(name);
    }
    Ok(stats)
}

/// One `tar -c` of the app's APK folder, re-packed into the `apps/<key>/apk` series.
pub fn backup_apks(
    dev: &dyn Device,
    app: &PhoneApp,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<ApkStats> {
    let dir = app.apk_dir().ok_or_else(|| {
        Error::Format(format!(
            "{}: its APK files are not in one folder",
            app.package()
        ))
    })?;
    let names = app.apk_names();
    let cmd = Cmd::new("tar")
        .args(["-c", "-f", "-", "-C", dir.as_str()])
        .args(names.iter().cloned());
    let mut stream = dev.read_stream(&cmd)?;
    let copied = copy_apks(&mut *stream, &names, writer, progress);
    let finished = stream.finish();
    match (copied, finished) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
        (Ok(_), Ok(out)) if out.code != 0 => Err(Error::Command {
            cmd: cmd.render(),
            code: out.code,
            stderr: out.stderr,
        }),
        (Ok(stats), Ok(_)) if stats.names.len() != names.len() => Err(Error::Format(format!(
            "{}: only {} of {} APK files could be read",
            app.package(),
            stats.names.len(),
            names.len()
        ))),
        (Ok(stats), Ok(_)) => Ok(stats),
    }
}

/// The manifest record of an app (APK names and sizes are updated from what was written).
pub fn record_for(app: &PhoneApp, details: &PackageDetails, key: String) -> AppRecord {
    AppRecord {
        package: app.package().to_string(),
        key,
        version_code: if details.version_code > 0 {
            details.version_code
        } else {
            app.listed.version_code
        },
        version_name: details.version_name.clone(),
        min_sdk: details.min_sdk,
        target_sdk: details.target_sdk,
        installer: app
            .listed
            .installer
            .clone()
            .or_else(|| details.installer.clone()),
        apks: app.apk_names(),
        apk_bytes: app.apk_bytes(),
        permissions: Vec::new(),
        data_bytes: 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallDecision {
    Install,
    SameInstalled,
    NewerInstalled(u64),
    NeedsNewerAndroid,
}

/// Skip same or newer installed versions; never downgrade (spec §8.6).
pub fn decide(rec: &AppRecord, installed: Option<u64>, target_sdk: u32) -> InstallDecision {
    if rec.min_sdk > target_sdk {
        return InstallDecision::NeedsNewerAndroid;
    }
    match installed {
        Some(v) if v == rec.version_code => InstallDecision::SameInstalled,
        Some(v) if v > rec.version_code => InstallDecision::NewerInstalled(v),
        _ => InstallDecision::Install,
    }
}

/// Plain words for `pm`'s answer. The phone prints `Failure [CODE: …]` on stdout (API 37),
/// so callers pass stdout and stderr together.
pub fn install_failure_message(text: &str) -> String {
    let code = text
        .split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
        .find(|w| w.starts_with("INSTALL_FAILED_") || w.starts_with("INSTALL_PARSE_FAILED_"))
        .unwrap_or("");
    let plain = match code {
        "INSTALL_FAILED_UPDATE_INCOMPATIBLE" => {
            "the phone has this app signed by someone else; uninstall it there first"
        }
        "INSTALL_FAILED_VERSION_DOWNGRADE" => "the phone has a newer version of this app",
        "INSTALL_FAILED_OLDER_SDK" => "the app needs a newer Android version",
        "INSTALL_FAILED_NO_MATCHING_ABIS" => "the app is made for another processor type",
        "INSTALL_FAILED_INSUFFICIENT_STORAGE" => "the phone is full",
        "INSTALL_FAILED_DEPRECATED_SDK_VERSION" => "the app is too old for this Android version",
        "INSTALL_FAILED_USER_RESTRICTED" => {
            "this phone blocks installs over USB (Xiaomi: turn on 'Install via USB'; Samsung: turn off Auto Blocker)"
        }
        "INSTALL_FAILED_VERIFICATION_FAILURE" | "INSTALL_FAILED_ABORTED" => {
            "Play Protect or someone on the phone stopped the install"
        }
        _ => "",
    };
    let detail = text
        .lines()
        .find(|l| l.contains("Failure"))
        .unwrap_or(text)
        .trim();
    if plain.is_empty() {
        format!("install failed: {detail}")
    } else {
        format!("{plain} ({code})")
    }
}

fn parse_session(text: &str) -> Option<u32> {
    let s = text.split_once('[')?.1;
    s.split_once(']')?.0.trim().parse().ok()
}

/// What an install tells its caller while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStep {
    /// So many more bytes were sent.
    Bytes(u64),
    /// The phone has everything and is taking its time; the text says what to do.
    Waiting(String),
}

/// `dev.run`, calling `on_slow` once if there is no answer after `slow_after`. It waits on.
fn run_noticing(
    dev: &dyn Device,
    cmd: &Cmd,
    slow_after: Duration,
    on_slow: impl FnOnce(),
) -> Result<CmdOutput> {
    std::thread::scope(|s| {
        let (tx, rx) = mpsc::channel::<()>();
        let run = s.spawn(move || {
            let _tx = tx; // dropped with the answer, which ends the wait below
            dev.run(cmd)
        });
        if rx.recv_timeout(slow_after) == Err(mpsc::RecvTimeoutError::Timeout) {
            on_slow();
        }
        run.join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

#[allow(clippy::too_many_arguments)]
fn write_and_commit(
    dev: &dyn Device,
    session: u32,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    rec: &AppRecord,
    notice_after: Duration,
    step: &mut dyn FnMut(InstallStep),
) -> Result<()> {
    let mut written = 0usize;
    for part in parts {
        let mut ar = open_part(root, part, password)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            let name = e.path()?.to_string_lossy().to_string();
            if name.contains('/') || !name.ends_with(".apk") || !rec.apks.contains(&name) {
                return Err(Error::UnsafePath(format!("{}: {name}", rec.package)));
            }
            let size = e.size();
            let cmd = Cmd::new("pm")
                .args(["install-write", "-S"])
                .arg(size.to_string())
                .arg(session.to_string())
                .arg(name.as_str())
                .arg("-");
            let mut sink = dev.write_stream(&cmd)?;
            let copied = std::io::copy(
                &mut Counting {
                    inner: &mut e,
                    progress: &mut |n| step(InstallStep::Bytes(n)),
                },
                &mut *sink,
            );
            let out = sink.finish()?;
            let copied = copied.map(|_| ()).map_err(Error::from);
            // pm's own words (like a full phone), not our broken pipe.
            let pm_stopped = copied.as_ref().err().is_none_or(Error::is_broken_pipe);
            if out.code != 0 && pm_stopped {
                return Err(Error::Phone(install_failure_message(&format!(
                    "{}{}",
                    out.text(),
                    out.stderr
                ))));
            }
            copied?;
            written += 1;
        }
    }
    if written != rec.apks.len() {
        return Err(Error::Format(format!(
            "{}: the backup has {written} of {} APK files",
            rec.package,
            rec.apks.len()
        )));
    }
    let commit = Cmd::new("pm").args(["install-commit".to_string(), session.to_string()]);
    let out = run_noticing(dev, &commit, notice_after, || {
        step(InstallStep::Waiting(format!(
            "Waiting for the phone: {} is not installed yet; if the phone asks about it (Play Protect), answer there",
            rec.package
        )));
    })?;
    let text = format!("{}{}", out.text(), out.stderr);
    if out.code == 0 && text.contains("Success") {
        Ok(())
    } else {
        Err(Error::Phone(install_failure_message(&text)))
    }
}

/// How long `pm install-commit` may take before the user is told to look at the phone:
/// Play Protect can wait there for a tap for minutes.
pub const INSTALL_NOTICE_AFTER: Duration = Duration::from_secs(10);

/// Abandons the sessions an attempt cut off by a lost phone left open, and forgets them.
/// Only this job installs apps on this phone (`Journal::lock_phone_for_job`).
fn close_earlier_sessions(dev: &dyn Device, journal: &Journal) -> Result<()> {
    for e in journal.pending(&dev.info().serial)? {
        if matches!(e.change, Change::InstallSession { .. }) {
            // On another error the entry stays for the next run; this install does not
            // depend on it.
            if let Err(gone @ Error::DeviceGone(_)) = undo_now(dev, journal, e.id) {
                return Err(gone);
            }
        }
    }
    Ok(())
}

/// Installs one app from its APK series in one session (spec §8.6 steps 3–6). The session
/// is journaled; on any failure it is abandoned, after a lost phone the retry or the next
/// run does it.
#[allow(clippy::too_many_arguments)]
pub fn install(
    dev: &dyn Device,
    journal: &Journal,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    rec: &AppRecord,
    with_installer: bool,
    notice_after: Duration,
    step: &mut dyn FnMut(InstallStep),
) -> Result<()> {
    close_earlier_sessions(dev, journal)?;
    for p in parts {
        verify_checksum(root, p)?;
    }
    let mut create = Cmd::new("pm")
        .args(["install-create", "-r", "-S"])
        .arg(rec.apk_bytes.to_string());
    if with_installer {
        if let Some(i) = &rec.installer {
            create = create.args(["-i", i.as_str()]);
        }
    }
    if dev.info().sdk >= 34 {
        create = create.arg("--bypass-low-target-sdk-block");
    }
    let out = dev.run(&create)?;
    let session = parse_session(&out.text()).ok_or_else(|| Error::Command {
        cmd: create.render(),
        code: out.code,
        stderr: format!("{}{}", out.text(), out.stderr),
    })?;
    let id = journal.record(&dev.info().serial, Change::InstallSession { session })?;
    let result = write_and_commit(dev, session, root, parts, password, rec, notice_after, step);
    if matches!(result, Err(Error::DeviceGone(_))) {
        return result; // the journal entry stays: the retry or the next run abandons it
    }
    if result.is_err() {
        // A failed commit already removed the session (the phone then answers 255): fine.
        // If the phone does not hear it, the entry stays for the next run.
        let _ = undo_now(dev, journal, id);
    } else {
        journal.clear(id)?;
    }
    result
}

/// Play Protect's "Verify apps over USB" (spec §8.6).
pub const PLAY_PROTECT_KEY: &str = "verifier_verify_adb_installs";

/// Pauses it until `resume_play_protect`; the old value is journaled first. None when it
/// was already off.
pub fn pause_play_protect(dev: &dyn Device, journal: &Journal) -> Result<Option<u64>> {
    let old = get_setting(dev, "global", PLAY_PROTECT_KEY)?;
    if old.as_deref() == Some("0") {
        return Ok(None);
    }
    let id = journal.record(
        &dev.info().serial,
        Change::Setting {
            namespace: "global".into(),
            key: PLAY_PROTECT_KEY.into(),
            old,
        },
    )?;
    put_setting(dev, "global", PLAY_PROTECT_KEY, Some("0"))?;
    Ok(Some(id))
}

pub fn resume_play_protect(dev: &dyn Device, journal: &Journal, id: u64) -> Result<()> {
    undo_now(dev, journal, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::{FakeApp, FakeDevice, apk_dir};
    use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSeriesWriter, PartSpec, open_part};
    use crate::format::{AppRecord, PartInfo};
    use crate::journal::Journal;
    use crate::model::capability::CategoryId;

    const CAMERA: &str = "android.permission.CAMERA";

    fn chat() -> FakeApp {
        FakeApp::new("com.example.chat", 7)
            .with_split("config.de")
            .granted_now(&[CAMERA])
            .from_store("com.android.vending")
    }

    fn store() -> FakeApp {
        let mut s = FakeApp::new("com.android.vending", 1);
        s.system = true;
        s
    }

    /// Backs up chat's APKs from a source phone into `root`; returns its record and parts.
    fn backed_up(root: &std::path::Path) -> (AppRecord, Vec<PartInfo>) {
        let src = FakeDevice::android(34);
        src.install_app(store());
        src.install_app(chat());
        let app = list_apps(&src).unwrap().remove(0);
        let details = package_details(&src, app.package()).unwrap();
        let rec = record_for(&app, &details, "com.example.chat".into());
        let mut w = PartSeriesWriter::new(PartSpec {
            root: root.into(),
            series: rec.apk_series(),
            category: CategoryId::Apps,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        });
        let mut seen = 0;
        let stats = backup_apks(&src, &app, &mut w, &mut |n| seen += n).unwrap();
        assert_eq!(stats.names, vec!["base.apk", "split_config.de.apk"]);
        assert_eq!(seen, stats.bytes);
        (rec, w.finish().unwrap())
    }

    fn fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/api37")
            .join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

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
    /// app asks for under `requested permissions:` (spike 2026-12-21).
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

    #[test]
    fn app_lists_from_the_command_line() {
        assert_eq!(
            parse_app_list("com.a.b, org.c.d").unwrap(),
            vec!["com.a.b", "org.c.d"]
        );
        assert!(matches!(
            parse_app_list("com.a.b,bad"),
            Err(Error::Usage(_))
        ));
    }

    #[test]
    fn backs_up_base_and_split_apks_and_records_the_app() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        assert_eq!(parts[0].path, "apps/com.example.chat/apk.0001.tar.zst");
        let mut ar = open_part(tmp.path(), &parts[0], None).unwrap();
        let names: Vec<String> = ar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["base.apk", "split_config.de.apk"]);
        assert_eq!(rec.version_code, 7);
        assert_eq!(rec.version_name, "1.7");
        assert_eq!(rec.installer.as_deref(), Some("com.android.vending"));
        assert_eq!(rec.apks, vec!["base.apk", "split_config.de.apk"]);
        assert!(
            rec.permissions.is_empty(),
            "permissions are added by the engine when picked"
        );
    }

    #[test]
    fn installs_with_the_original_installer_and_clears_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(35).with_serial("NEW");
        target.install_app(store());
        let journal = Journal::new(tmp.path().join(".state"));
        let mut sent = 0;
        install(
            &target,
            &journal,
            tmp.path(),
            &parts,
            None,
            &rec,
            true,
            INSTALL_NOTICE_AFTER,
            &mut |s| {
                if let InstallStep::Bytes(n) = s {
                    sent += n;
                }
            },
        )
        .unwrap();
        let got = target.app("com.example.chat").unwrap();
        assert_eq!(got.version_code, 7);
        assert_eq!(got.installer.as_deref(), Some("com.android.vending"));
        assert_eq!(got.splits, vec!["config.de".to_string()]);
        assert_eq!(sent, rec.apk_bytes);
        assert!(journal.pending("NEW").unwrap().is_empty());
        assert!(
            target
                .log()
                .iter()
                .any(|c| c.contains("--bypass-low-target-sdk-block"))
        );
        let old = FakeDevice::android(33).with_serial("OLD");
        install(
            &old,
            &journal,
            tmp.path(),
            &parts,
            None,
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(old.app("com.example.chat").unwrap().installer, None);
        assert!(!old.log().iter().any(|c| c.contains("bypass")));
    }

    /// The phone prints the refusal on stdout (spike 2026-12-21); the words come from it.
    #[test]
    fn a_refused_install_is_abandoned_and_explained() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.install_app(FakeApp::new("com.example.chat", 5).signed_by("someone-else"));
        let journal = Journal::new(tmp.path().join(".state"));
        let err = install(
            &target,
            &journal,
            tmp.path(),
            &parts,
            None,
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, Error::Phone(_)), "{err:?}");
        let err = err.to_string();
        assert!(err.contains("signed by someone else"), "{err}");
        assert!(err.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"), "{err}");
        assert_eq!(target.open_sessions(), 0);
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_phone_that_stops_reading_an_apk_is_quoted() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.stop_next_install_write("Failure [INSTALL_FAILED_INSUFFICIENT_STORAGE]");
        let journal = Journal::new(tmp.path().join(".state"));
        let err = install(
            &target,
            &journal,
            tmp.path(),
            &parts,
            None,
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("the phone is full"), "{err}");
    }

    #[test]
    fn a_lost_phone_leaves_the_session_for_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.disconnect_next_stream(1);
        let journal = Journal::new(tmp.path().join(".state"));
        let r = install(
            &target,
            &journal,
            tmp.path(),
            &parts,
            None,
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        );
        assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
        crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(target.open_sessions(), 0);
    }

    #[test]
    fn a_session_the_phone_could_not_abandon_stays_in_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        let journal = Journal::new(tmp.path().join(".state"));
        let run = || {
            install(
                &target,
                &journal,
                tmp.path(),
                &parts,
                None,
                &rec,
                false,
                INSTALL_NOTICE_AFTER,
                &mut |_| {},
            )
        };
        target.disconnect_next_stream(1);
        assert!(matches!(run(), Err(Error::DeviceGone(_))));
        // Right after a restart the package service is not up yet.
        target.fail_next_run(20, "cmd: Can't find service: package");
        run().unwrap();
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
        assert_eq!(target.open_sessions(), 1);
        crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(target.open_sessions(), 0);
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_phone_lost_while_a_failed_install_is_abandoned_keeps_the_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.stop_next_install_write("Failure [INSTALL_FAILED_INSUFFICIENT_STORAGE]");
        target.disconnect_on("pm install-abandon 101", 1);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = install(
            &target,
            &journal,
            tmp.path(),
            &parts,
            None,
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("the phone is full"), "{err}");
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
        crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(target.open_sessions(), 0);
    }

    #[test]
    fn decides_what_to_do_with_an_app() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, _) = backed_up(tmp.path());
        assert_eq!(decide(&rec, None, 34), InstallDecision::Install);
        assert_eq!(decide(&rec, Some(6), 34), InstallDecision::Install);
        assert_eq!(decide(&rec, Some(7), 34), InstallDecision::SameInstalled);
        assert_eq!(
            decide(&rec, Some(9), 34),
            InstallDecision::NewerInstalled(9)
        );
        assert_eq!(decide(&rec, None, 27), InstallDecision::NeedsNewerAndroid);
    }

    #[test]
    fn failure_codes_become_plain_words() {
        let m = install_failure_message(
            "Failure [INSTALL_FAILED_USER_RESTRICTED: Install canceled by user]\n",
        );
        assert!(
            m.contains("Install via USB") && m.contains("INSTALL_FAILED_USER_RESTRICTED"),
            "{m}"
        );
        let m = install_failure_message("Failure [INSTALL_FAILED_SOMETHING_NEW: x]");
        assert_eq!(
            m,
            "install failed: Failure [INSTALL_FAILED_SOMETHING_NEW: x]"
        );
        let fixture = fixture("install-commit-fail.stdout");
        let m = install_failure_message(&fixture);
        assert!(
            m.starts_with("the phone has this app signed by someone else"),
            "{m}"
        );
    }

    #[test]
    fn play_protect_is_paused_and_always_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let d = FakeDevice::android(34);
        d.set_setting("global", PLAY_PROTECT_KEY, "1");
        let id = pause_play_protect(&d, &journal).unwrap().unwrap();
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("0"));
        assert_eq!(journal.pending(&d.info().serial).unwrap().len(), 1);
        resume_play_protect(&d, &journal, id).unwrap();
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("1"));
        assert!(journal.pending(&d.info().serial).unwrap().is_empty());

        assert!(pause_play_protect(&d, &journal).unwrap().is_some());
        crate::journal::recover(&d, &journal).unwrap(); // a crash: the next run puts it back
        assert_eq!(d.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("1"));

        let off = FakeDevice::android(34);
        off.set_setting("global", PLAY_PROTECT_KEY, "0");
        assert_eq!(pause_play_protect(&off, &journal).unwrap(), None);
        let unset = FakeDevice::android(34).with_serial("U");
        let id = pause_play_protect(&unset, &journal).unwrap().unwrap();
        resume_play_protect(&unset, &journal, id).unwrap();
        assert_eq!(unset.setting("global", PLAY_PROTECT_KEY), None);
    }
}
