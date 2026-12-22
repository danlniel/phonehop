//! Cleanup journal (spec §10): every change phonehop makes to a phone is recorded here
//! before it is made, so a later run can undo it after a crash or a pulled cable.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::category::deviceid;
use crate::cmd::Cmd;
use crate::device::Device;
use crate::time::{now_secs, utc_iso};
use crate::{Error, Result};

/// The only phone folder phonehop writes temporary files to.
pub const PHONE_TEMP_ROOT: &str = "/data/local/tmp/phonehop";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    /// A phone setting was changed; `old` is None when it was unset.
    Setting {
        namespace: String,
        key: String,
        old: Option<String>,
    },
    /// A temporary file or folder under PHONE_TEMP_ROOT.
    PhoneTemp { path: String },
    /// An app install session that is not committed yet.
    InstallSession { session: u32 },
    /// The Android framework was stopped (`stop`) and must be started again.
    FrameworkStopped,
    /// A restore of `backup` is sending files; `log` (in the journal folder) lists them.
    RestoreFiles { backup: String, log: String },
    /// The data of `package` is being replaced.
    AppDataRestore { package: String },
}

impl Change {
    pub fn kind(&self) -> &'static str {
        match self {
            Change::Setting { .. } => "setting",
            Change::PhoneTemp { .. } => "phone_temp",
            Change::InstallSession { .. } => "install_session",
            Change::FrameworkStopped => "framework_stopped",
            Change::RestoreFiles { .. } => "restore_files",
            Change::AppDataRestore { .. } => "app_data_restore",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub serial: String,
    pub created_at: String,
    #[serde(flatten)]
    pub change: Change,
}

#[derive(Debug, Clone)]
pub struct Journal {
    dir: PathBuf,
}

impl Journal {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Journal { dir: dir.into() }
    }

    /// The journal in phonehop's per-user state folder.
    pub fn in_state_dir() -> Self {
        Journal::new(crate::adbfetch::state_dir())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self) -> PathBuf {
        self.dir.join("journal.json")
    }

    fn load(&self) -> Result<Vec<Entry>> {
        match fs::read(self.file()) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, entries: &[Entry]) -> Result<()> {
        let tmp = self.dir.join("journal.json.partial");
        let mut f = File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(entries)?)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, self.file())?;
        Ok(())
    }

    /// Runs `f` on the entries under the journal's lock, and saves them if `f` changed them.
    /// Two phonehop processes (two phones) never lose each other's entries.
    fn locked<T>(&self, f: impl FnOnce(&mut Vec<Entry>) -> T) -> Result<T> {
        fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("journal.lock"))?;
        fs4::fs_std::FileExt::lock_exclusive(&lock)?;
        let mut entries = self.load()?;
        let before = entries.clone();
        let out = f(&mut entries);
        if entries != before {
            self.save(&entries)?;
        }
        Ok(out) // dropping `lock` releases it
    }

    pub fn record(&self, serial: &str, change: Change) -> Result<u64> {
        self.locked(|entries| {
            let id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
            entries.push(Entry {
                id,
                serial: serial.to_string(),
                created_at: utc_iso(now_secs()),
                change,
            });
            id
        })
    }

    pub fn clear(&self, id: u64) -> Result<()> {
        self.locked(|entries| entries.retain(|e| e.id != id))
    }

    pub fn pending(&self, serial: &str) -> Result<Vec<Entry>> {
        // Reading never creates the state folder: most runs have nothing to undo.
        if !self.file().exists() {
            return Ok(Vec::new());
        }
        self.locked(|entries| {
            entries
                .iter()
                .filter(|e| e.serial == serial)
                .cloned()
                .collect()
        })
    }

    pub fn get(&self, id: u64) -> Result<Option<Entry>> {
        if !self.file().exists() {
            return Ok(None);
        }
        self.locked(|entries| entries.iter().find(|e| e.id == id).cloned())
    }
}

impl Journal {
    /// A restore log's path: logs live next to the journal.
    pub fn log_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

/// The paths a restore sends to the phone, one JSON string per line, each line flushed
/// before its file goes out (spec §8.5). Not fsynced: it only has to outlive phonehop.
pub struct RestoreLog {
    file: File,
}

impl RestoreLog {
    pub fn create(path: &Path) -> Result<RestoreLog> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(RestoreLog {
            file: OpenOptions::new().create(true).append(true).open(path)?,
        })
    }

    pub fn append(&mut self, rel: &str) -> Result<()> {
        let mut line = serde_json::to_string(rel)?;
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.file.flush()?;
        Ok(())
    }
}

/// The paths in a restore log; a line cut off by a crash is skipped.
pub fn read_log(path: &Path) -> Result<Vec<String>> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for line in BufReader::new(f).lines() {
        if let Ok(p) = serde_json::from_str::<String>(&line?) {
            out.push(p);
        }
    }
    Ok(out)
}

/// `settings get`: None when unset (Android prints `null`).
pub fn get_setting(dev: &dyn Device, namespace: &str, key: &str) -> Result<Option<String>> {
    let cmd = Cmd::new("settings").args(["get", namespace, key]);
    let v = dev.run(&cmd)?.check(&cmd)?.text().trim().to_string();
    Ok((v != "null" && !v.is_empty()).then_some(v))
}

/// `settings put`, or `settings delete` for None.
pub fn put_setting(
    dev: &dyn Device,
    namespace: &str,
    key: &str,
    value: Option<&str>,
) -> Result<()> {
    let cmd = match value {
        Some(v) => Cmd::new("settings").args(["put", namespace, key, v]),
        None => Cmd::new("settings").args(["delete", namespace, key]),
    };
    dev.run(&cmd)?.check(&cmd)?;
    Ok(())
}

/// Undoes one change. Ok(Some(what was done)); Ok(None) for the kinds a later restore
/// finishes instead (`restore_files`, `app_data_restore`).
pub fn undo(dev: &dyn Device, change: &Change) -> Result<Option<String>> {
    match change {
        Change::Setting {
            namespace,
            key,
            old,
        } => {
            put_setting(dev, namespace, key, old.as_deref())?;
            Ok(Some(format!(
                "set {namespace} setting {key} back to {}",
                old.as_deref().unwrap_or("its default")
            )))
        }
        Change::PhoneTemp { path } => {
            let inside =
                path.starts_with(&format!("{PHONE_TEMP_ROOT}/")) || path == PHONE_TEMP_ROOT;
            if !inside || path.contains("/../") || path.ends_with("/..") {
                return Err(Error::UnsafePath(path.clone()));
            }
            let cmd = Cmd::new("rm").args(["-rf", path.as_str()]);
            dev.run(&cmd)?.check(&cmd)?;
            Ok(Some(
                "removed phonehop's temporary files from the phone".into(),
            ))
        }
        Change::InstallSession { session } => {
            // The session may be gone already (committed, or the phone restarted): fine.
            dev.run(&Cmd::new("pm").args(["install-abandon".to_string(), session.to_string()]))?;
            Ok(Some("cancelled an unfinished app install".into()))
        }
        Change::FrameworkStopped => {
            let cmd = Cmd::new("start").root();
            dev.run(&cmd)?.check(&cmd)?;
            Ok(Some("started the phone's Android framework again".into()))
        }
        Change::RestoreFiles { .. } | Change::AppDataRestore { .. } => Ok(None),
    }
}

fn still_open(change: &Change) -> String {
    match change {
        Change::RestoreFiles { .. } => {
            "an earlier restore to this phone was cut short; restoring the same backup again finishes it"
                .into()
        }
        Change::AppDataRestore { package } => format!(
            "the app data of {package} was being replaced when phonehop stopped; restore it again or clear the app's data"
        ),
        other => format!("an earlier change is still open ({})", other.kind()),
    }
}

/// The step that made change `id` is finished: undo it now and forget it.
pub fn undo_now(dev: &dyn Device, journal: &Journal, id: u64) -> Result<()> {
    if let Some(e) = journal.get(id)? {
        undo(dev, &e.change)?;
        journal.clear(id)?;
    }
    Ok(())
}

fn recover_entry(
    dev: &dyn Device,
    journal: &Journal,
    e: &Entry,
    notices: &mut Vec<String>,
) -> Result<()> {
    match undo(dev, &e.change) {
        Ok(Some(done)) => {
            journal.clear(e.id)?;
            notices.push(format!("An earlier run was interrupted: {done}."));
        }
        Ok(None) => notices.push(still_open(&e.change)),
        Err(Error::DeviceGone(s)) => return Err(Error::DeviceGone(s)),
        Err(err) => notices.push(format!(
            "could not undo an earlier change ({}): {err}",
            e.change.kind()
        )),
    }
    Ok(())
}

/// Start of every job (spec §10): undo what an earlier run left on this phone, before
/// anything else. One notice per entry; an undo that fails keeps its entry and says so.
/// A stopped framework is started first, and waited for: settings cannot be put back
/// while it is down.
pub fn recover(dev: &dyn Device, journal: &Journal) -> Result<Vec<String>> {
    let mut notices = Vec::new();
    let (stopped, rest): (Vec<Entry>, Vec<Entry>) = journal
        .pending(&dev.info().serial)?
        .into_iter()
        .partition(|e| matches!(e.change, Change::FrameworkStopped));
    for e in &stopped {
        recover_entry(dev, journal, e, &mut notices)?;
    }
    if !stopped.is_empty() {
        match deviceid::wait_for_framework(dev, deviceid::FRAMEWORK_TIMEOUT) {
            Ok(()) => {}
            Err(Error::DeviceGone(s)) => return Err(Error::DeviceGone(s)),
            Err(err) => notices.push(err.to_string()),
        }
    }
    for e in &rest {
        recover_entry(dev, journal, e, &mut notices)?;
    }
    Ok(notices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::RootMode;
    use crate::device::fake::FakeDevice;

    const KEY: &str = "verifier_verify_adb_installs";

    fn setting_change(old: Option<&str>) -> Change {
        Change::Setting {
            namespace: "global".into(),
            key: KEY.into(),
            old: old.map(str::to_string),
        }
    }

    #[test]
    fn entries_survive_a_new_handle_and_are_per_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let a = j.record("S1", Change::FrameworkStopped).unwrap();
        let b = j
            .record(
                "S2",
                Change::PhoneTemp {
                    path: format!("{PHONE_TEMP_ROOT}/x"),
                },
            )
            .unwrap();
        assert_ne!(a, b);
        let again = Journal::new(tmp.path());
        assert_eq!(again.pending("S1").unwrap().len(), 1);
        again.clear(a).unwrap();
        assert!(j.pending("S1").unwrap().is_empty());
        assert_eq!(j.pending("S2").unwrap()[0].id, b);
        assert_eq!(j.get(b).unwrap().unwrap().serial, "S2");
        let text = std::fs::read_to_string(tmp.path().join("journal.json")).unwrap();
        assert!(text.contains("\"kind\": \"phone_temp\""), "{text}");
    }

    #[test]
    fn reading_a_journal_that_does_not_exist_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path().join("state"));
        assert!(j.pending("S1").unwrap().is_empty());
        assert!(j.get(1).unwrap().is_none());
        assert!(!tmp.path().join("state").exists());
    }

    #[test]
    fn writers_in_parallel_keep_every_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let d = dir.clone();
                std::thread::spawn(move || {
                    Journal::new(d)
                        .record(&format!("S{i}"), Change::FrameworkStopped)
                        .unwrap()
                })
            })
            .collect();
        let mut ids: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 8);
        let total: usize = (0..8)
            .map(|i| Journal::new(&dir).pending(&format!("S{i}")).unwrap().len())
            .sum();
        assert_eq!(total, 8);
    }

    #[test]
    fn recover_undoes_settings_temp_files_and_a_stopped_framework() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        dev.put_file(&format!("{PHONE_TEMP_ROOT}/job1/a.apk"), b"x", 1);
        j.record(&s, setting_change(Some("1"))).unwrap();
        j.record(
            &s,
            Change::PhoneTemp {
                path: format!("{PHONE_TEMP_ROOT}/job1"),
            },
        )
        .unwrap();
        dev.run(&Cmd::new("stop").root()).unwrap();
        assert!(!dev.framework_running());
        j.record(&s, Change::FrameworkStopped).unwrap();
        j.record("OTHER", Change::FrameworkStopped).unwrap();

        let notices = recover(&dev, &j).unwrap();
        assert_eq!(notices.len(), 3, "{notices:?}");
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("1"));
        assert!(!dev.exists(&format!("{PHONE_TEMP_ROOT}/job1/a.apk")));
        assert!(dev.framework_running());
        assert!(j.pending(&s).unwrap().is_empty());
        assert_eq!(
            j.pending("OTHER").unwrap().len(),
            1,
            "other phones keep theirs"
        );
    }

    /// Settings come back a moment after the framework (see `deviceid::wait_for_framework`):
    /// the setting is put back only once they answer, not lost with a "could not undo".
    #[test]
    fn recover_waits_for_settings_after_starting_the_framework() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        j.record(&s, setting_change(Some("1"))).unwrap();
        dev.run(&Cmd::new("stop").root()).unwrap();
        j.record(&s, Change::FrameworkStopped).unwrap();
        dev.settings_late_after_start(3);

        let notices = recover(&dev, &j).unwrap();
        assert_eq!(
            dev.setting("global", KEY).as_deref(),
            Some("1"),
            "{notices:?}"
        );
        assert!(j.pending(&s).unwrap().is_empty(), "{notices:?}");
        assert!(
            notices.iter().all(|n| !n.contains("could not")),
            "{notices:?}"
        );
    }

    #[test]
    fn an_unset_setting_is_deleted_again() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        dev.set_setting("global", KEY, "0");
        let id = j.record(&dev.info().serial, setting_change(None)).unwrap();
        undo_now(&dev, &j, id).unwrap();
        assert_eq!(dev.setting("global", KEY), None);
        assert!(j.get(id).unwrap().is_none());
    }

    #[test]
    fn entries_a_later_run_finishes_stay_and_are_explained() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        j.record(
            &s,
            Change::RestoreFiles {
                backup: "b".into(),
                log: "restore-1.log".into(),
            },
        )
        .unwrap();
        j.record(
            &s,
            Change::AppDataRestore {
                package: "com.example.chat".into(),
            },
        )
        .unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert!(notices[0].contains("cut short"), "{notices:?}");
        assert!(notices[1].contains("com.example.chat"), "{notices:?}");
        assert_eq!(j.pending(&s).unwrap().len(), 2);
    }

    #[test]
    fn a_temp_path_outside_phonehops_folder_is_never_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        dev.put_file("/storage/emulated/0/DCIM/a.jpg", b"a", 1);
        j.record(
            &dev.info().serial,
            Change::PhoneTemp {
                path: "/storage/emulated/0/DCIM".into(),
            },
        )
        .unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert!(notices[0].starts_with("could not undo"), "{notices:?}");
        assert!(dev.exists("/storage/emulated/0/DCIM/a.jpg"));
        assert_eq!(j.pending(&dev.info().serial).unwrap().len(), 1);
    }

    #[test]
    fn settings_helpers() {
        let dev = FakeDevice::android(34);
        assert_eq!(get_setting(&dev, "global", KEY).unwrap(), None);
        put_setting(&dev, "global", KEY, Some("1")).unwrap();
        assert_eq!(
            get_setting(&dev, "global", KEY).unwrap().as_deref(),
            Some("1")
        );
        put_setting(&dev, "global", KEY, None).unwrap();
        assert_eq!(get_setting(&dev, "global", KEY).unwrap(), None);
    }

    #[test]
    fn a_restore_log_reads_back_and_skips_a_torn_line() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let path = j.log_path("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.append("DCIM/a b.jpg").unwrap();
        log.append("Download/new\nline.txt").unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\"DCIM/cu")
            .unwrap();
        assert_eq!(
            read_log(&path).unwrap(),
            vec![
                "DCIM/a b.jpg".to_string(),
                "Download/new\nline.txt".to_string()
            ]
        );
        assert!(
            read_log(&tmp.path().join("missing.log"))
                .unwrap()
                .is_empty()
        );
    }
}
