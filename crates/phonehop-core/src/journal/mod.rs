//! Cleanup journal (spec §10): every change phonehop makes to a phone is recorded here
//! before it is made, so a later run can undo it after a crash or a pulled cable.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::category::device_id;
use crate::device::Device;
use crate::device::cmd::Cmd;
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
        /// Must be there, null included: without it the old value is not known.
        #[serde(deserialize_with = "Option::deserialize")]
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
        Journal::new(crate::device::adb_program::state_dir())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self) -> PathBuf {
        self.dir.join("journal.json")
    }

    /// The entries as they are in the file: a newer phonehop's entries and fields must
    /// survive every rewrite, also when this version cannot read them.
    fn load(&self) -> Result<Vec<Value>> {
        match fs::read(self.file()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|_| Error::JournalDamaged(self.file())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, entries: &[Value]) -> Result<()> {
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
    fn locked<T>(&self, f: impl FnOnce(&mut Vec<Value>) -> Result<T>) -> Result<T> {
        fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("journal.lock"))?;
        fs4::fs_std::FileExt::lock_exclusive(&lock)?;
        let mut entries = self.load()?;
        let before = entries.clone();
        let out = f(&mut entries)?;
        if entries != before {
            self.save(&entries)?;
        }
        Ok(out) // dropping `lock` releases it
    }

    /// The entries as they are; reading never creates the state folder: most runs have
    /// nothing to undo.
    fn read(&self) -> Result<Vec<Value>> {
        if !self.file().exists() {
            return Ok(Vec::new());
        }
        self.locked(|entries| Ok(entries.clone()))
    }

    pub fn record(&self, serial: &str, change: Change) -> Result<u64> {
        self.locked(|entries| {
            let last = entries.iter().filter_map(|v| v["id"].as_u64()).max();
            let id = last.unwrap_or(0).saturating_add(1);
            entries.push(serde_json::to_value(Entry {
                id,
                serial: serial.to_string(),
                created_at: utc_iso(now_secs()),
                change,
            })?);
            Ok(id)
        })
    }

    /// Forgets an entry; one this version cannot read stays.
    pub fn clear(&self, id: u64) -> Result<()> {
        self.locked(|entries| {
            entries.retain(|v| known(v).is_none_or(|e| e.id != id));
            Ok(())
        })
    }

    /// This phone's open changes, without the entries this version cannot read.
    pub fn pending(&self, serial: &str) -> Result<Vec<Entry>> {
        let mut entries: Vec<Entry> = self.read()?.iter().filter_map(known).collect();
        entries.retain(|e| e.serial == serial);
        Ok(entries)
    }

    pub fn get(&self, id: u64) -> Result<Option<Entry>> {
        Ok(self.read()?.iter().filter_map(known).find(|e| e.id == id))
    }

    /// One notice per entry this version cannot read that is, or may be, for this phone.
    fn unknown_notices(&self, serial: &str) -> Result<Vec<String>> {
        Ok(self
            .read()?
            .iter()
            .filter(|v| known(v).is_none() && v["serial"].as_str().is_none_or(|s| s == serial))
            .map(|v| {
                format!(
                    "an entry from a newer phonehop ({}) in {} was left as it is; run that version to undo it",
                    v["kind"].as_str().unwrap_or("unknown"),
                    self.file().display()
                )
            })
            .collect())
    }
}

/// None for an entry a newer phonehop wrote, or one with fields missing.
fn known(v: &Value) -> Option<Entry> {
    Entry::deserialize(v).ok()
}

impl Journal {
    /// A restore log's path: logs live next to the journal.
    pub fn log_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

const PHONE_BUSY: &str = "another phonehop is working on this phone";

/// Held for a whole backup or restore. Dropping it, or a crash, releases it.
#[derive(Debug)]
pub struct PhoneLock {
    file: File,
}

impl Drop for PhoneLock {
    /// Closing the file is not enough while a child process just being started still has a
    /// copy of it.
    fn drop(&mut self) {
        let _ = fs4::fs_std::FileExt::unlock(&self.file);
    }
}

impl Journal {
    /// The lock of one phone; None while another phonehop holds it. Not the journal's own
    /// lock, which is only ever held for a moment while the file is read or written.
    pub fn lock_phone(&self, serial: &str) -> Result<Option<PhoneLock>> {
        let path = self.phone_lock_path(serial);
        let named =
            |e: std::io::Error| std::io::Error::new(e.kind(), format!("{}: {e}", path.display()));
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(named)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(named)?;
        let locked = fs4::fs_std::FileExt::try_lock_exclusive(&file).map_err(named)?;
        Ok(locked.then_some(PhoneLock { file }))
    }

    /// The lock a backup or restore holds from before its first phone command to its end.
    pub fn lock_phone_for_job(&self, serial: &str) -> Result<PhoneLock> {
        self.lock_phone(serial)?
            .ok_or_else(|| Error::Phone(format!("{PHONE_BUSY}; wait until it is done")))
    }

    /// `phones/<serial>.lock`: a wireless serial has a `:`, which Windows refuses.
    fn phone_lock_path(&self, serial: &str) -> PathBuf {
        let name: String = serial
            .chars()
            .map(|c| match c {
                'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
                _ => '_',
            })
            .collect();
        self.dir.join("phones").join(format!("{name}.lock"))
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
            let cmd = Cmd::new("pm").args(["install-abandon".to_string(), session.to_string()]);
            let out = dev.run(&cmd)?;
            // The session may be gone already (committed, or failed): fine. But a phone that
            // has just restarted may not have its package service yet, or never answer (-1).
            let unheard = |text: &str| text.contains("Can't find service");
            if out.code == -1 || unheard(&out.stderr) || unheard(&out.text()) {
                return Err(Error::Command {
                    cmd: cmd.render(),
                    code: out.code,
                    stderr: format!("{}{}", out.text(), out.stderr),
                });
            }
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
/// while it is down. Entries this version cannot read are left alone, with a notice.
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
        match device_id::wait_for_framework(dev, device_id::FRAMEWORK_TIMEOUT) {
            Ok(()) => {}
            Err(Error::DeviceGone(s)) => return Err(Error::DeviceGone(s)),
            Err(err) => notices.push(err.to_string()),
        }
    }
    for e in &rest {
        recover_entry(dev, journal, e, &mut notices)?;
    }
    notices.extend(journal.unknown_notices(&dev.info().serial)?);
    Ok(notices)
}

/// `recover` for a command that takes no part in the one-job-per-phone rule (`check`):
/// while a job runs on this phone, its open changes are its own and stay. A damaged journal
/// is a notice here: `check` changes nothing on the phone, so it can still run.
pub fn recover_unless_busy(dev: &dyn Device, journal: &Journal) -> Result<Vec<String>> {
    let serial = &dev.info().serial;
    if !journal.file().exists() && !journal.phone_lock_path(serial).exists() {
        return Ok(Vec::new()); // nothing to undo, no job ever ran: create nothing
    }
    let Some(_lock) = journal.lock_phone(serial)? else {
        return Ok(vec![format!(
            "{PHONE_BUSY}; unfinished changes of earlier runs were not looked at"
        )]);
    };
    match recover(dev, journal) {
        Err(e @ Error::JournalDamaged(_)) => Ok(vec![e.to_string()]),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::cmd::RootMode;
    use crate::fake_phone::FakeDevice;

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

    /// Settings come back a moment after the framework (see `device_id::wait_for_framework`):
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

    fn raw(dir: &Path) -> Vec<serde_json::Value> {
        serde_json::from_slice(&std::fs::read(dir.join("journal.json")).unwrap()).unwrap()
    }

    /// Entries this version cannot read: a new kind, a known kind without its fields, no
    /// `id` or `serial`, and not even an object.
    fn unknown_entries(serial: &str) -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({"id": 7, "serial": serial, "created_at": "2027-01-01T00:00:00Z",
                "kind": "sms_role", "old": {"holder": "com.example.sms", "users": [0, 10]}}),
            serde_json::json!({"id": 3, "serial": serial, "created_at": "2027-01-01T00:00:00Z",
                "kind": "phone_temp"}),
            // Without `old` nobody knows what to put back; null would mean "was unset".
            serde_json::json!({"id": 4, "serial": serial, "created_at": "2027-01-01T00:00:00Z",
                "kind": "setting", "namespace": "global", "key": "other", "previous": "1"}),
            serde_json::json!({"note": "no id, serial or kind"}),
            serde_json::json!("x"),
        ]
    }

    fn write_raw(dir: &Path, entries: &[serde_json::Value]) {
        std::fs::write(
            dir.join("journal.json"),
            serde_json::to_vec(entries).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn unknown_entries_survive_every_rewrite_and_their_ids_are_not_reused() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let unknown = unknown_entries("S1");
        write_raw(tmp.path(), &unknown);
        let id = j.record("S1", Change::FrameworkStopped).unwrap();
        assert_eq!(id, 8);
        assert_eq!(raw(tmp.path())[..5], unknown);
        assert_eq!(j.pending("S1").unwrap().len(), 1);
        assert!(j.get(7).unwrap().is_none());
        j.clear(id).unwrap();
        j.clear(7).unwrap();
        assert_eq!(raw(tmp.path()), unknown);
    }

    /// A known kind with a field only a newer version has: undone here, but until then the
    /// field stays for that version.
    #[test]
    fn a_rewrite_keeps_fields_it_does_not_know() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let entry = serde_json::json!({"id": 1, "serial": "S1",
            "created_at": "2027-01-01T00:00:00Z", "kind": "framework_stopped", "user": 10});
        write_raw(tmp.path(), std::slice::from_ref(&entry));
        let id = j.record("S2", Change::FrameworkStopped).unwrap();
        j.clear(id).unwrap();
        assert_eq!(raw(tmp.path()), [entry]);
        assert_eq!(j.pending("S1").unwrap().len(), 1);
    }

    #[test]
    fn recover_skips_unknown_entries_with_a_notice_and_undoes_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        dev.put_file(&format!("{PHONE_TEMP_ROOT}/job1/a.apk"), b"x", 1);
        j.record(&s, setting_change(Some("1"))).unwrap();
        let mut entries = raw(tmp.path());
        let unknown = unknown_entries(&s);
        entries.extend(unknown.clone());
        let other = serde_json::json!({"id": 9, "serial": "OTHER", "kind": "sms_role"});
        entries.push(other.clone());
        write_raw(tmp.path(), &entries);
        j.record(
            &s,
            Change::PhoneTemp {
                path: format!("{PHONE_TEMP_ROOT}/job1"),
            },
        )
        .unwrap();

        let notices = recover(&dev, &j).unwrap();
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("1"));
        assert!(!dev.exists(&format!("{PHONE_TEMP_ROOT}/job1/a.apk")));
        let path = tmp.path().join("journal.json");
        let left: Vec<&String> = notices
            .iter()
            .filter(|n| n.contains("was left as it is"))
            .collect();
        let expected: Vec<String> = ["sms_role", "phone_temp", "setting", "unknown", "unknown"]
            .iter()
            .map(|kind| {
                format!(
                    "an entry from a newer phonehop ({kind}) in {} was left as it is; run that version to undo it",
                    path.display()
                )
            })
            .collect();
        assert_eq!(left, expected.iter().collect::<Vec<_>>());
        assert_eq!(notices.len(), 7, "{notices:?}");
        let mut kept = unknown;
        kept.push(other);
        assert_eq!(raw(tmp.path()), kept);
    }

    #[test]
    fn a_damaged_journal_is_named_and_left_alone() {
        for damaged in ["", "[{\"id\": 1", "{\"id\": 1}"] {
            let tmp = tempfile::tempdir().unwrap();
            let j = Journal::new(tmp.path());
            let path = tmp.path().join("journal.json");
            std::fs::write(&path, damaged).unwrap();
            let dev = FakeDevice::android(34);
            let expected = format!(
                "phonehop's cleanup journal {} is damaged, so changes an earlier run made to a phone cannot be undone; look at it, then move it away to continue",
                path.display()
            );
            assert_eq!(recover(&dev, &j).unwrap_err().to_string(), expected);
            let err = j.record("S1", Change::FrameworkStopped).unwrap_err();
            assert_eq!(err.to_string(), expected);
            assert_eq!(recover_unless_busy(&dev, &j).unwrap(), [expected]);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
            assert!(dev.log().is_empty(), "{:?}", dev.log());
        }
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
    fn one_job_per_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let held = j.lock_phone("192.168.1.5:5555").unwrap();
        assert!(held.is_some());
        assert!(tmp.path().join("phones/192.168.1.5_5555.lock").exists());
        assert!(j.lock_phone("192.168.1.5:5555").unwrap().is_none());
        assert!(j.lock_phone("OTHER").unwrap().is_some());
        // The journal has its own lock: the job that holds the phone still writes to it.
        j.record("192.168.1.5:5555", Change::FrameworkStopped)
            .unwrap();
        drop(held);
        assert!(j.lock_phone("192.168.1.5:5555").unwrap().is_some());
    }

    /// The running job's changes look like leftovers to anyone else.
    #[test]
    fn check_leaves_a_running_jobs_changes_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        let held = j.lock_phone(&s).unwrap();
        j.record(&s, setting_change(Some("1"))).unwrap();
        let notices = recover_unless_busy(&dev, &j).unwrap();
        assert!(
            notices.len() == 1 && notices[0].contains("another phonehop is working"),
            "{notices:?}"
        );
        assert_eq!(j.pending(&s).unwrap().len(), 1);
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("0"));
        drop(held);
        recover_unless_busy(&dev, &j).unwrap();
        assert!(j.pending(&s).unwrap().is_empty());
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("1"));
    }

    /// A child process started at the wrong moment holds a copy of the lock's file for an
    /// instant; the lock must end with the job all the same.
    #[cfg(unix)]
    #[test]
    fn a_dropped_phone_lock_is_free_even_if_its_file_was_inherited() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let lock = journal.lock_phone("S1").unwrap().unwrap();
        let _inherited = lock.file.try_clone().unwrap();
        assert!(journal.lock_phone("S1").unwrap().is_none());
        drop(lock);
        assert!(journal.lock_phone("S1").unwrap().is_some());
    }

    #[test]
    fn a_check_with_nothing_to_undo_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path().join("state"));
        let dev = FakeDevice::android(34);
        assert!(recover_unless_busy(&dev, &j).unwrap().is_empty());
        assert!(!tmp.path().join("state").exists());
    }

    #[test]
    fn a_state_folder_that_cannot_be_used_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("state");
        std::fs::write(&file, b"x").unwrap();
        let err = Journal::new(&file)
            .lock_phone("S1")
            .unwrap_err()
            .to_string();
        assert!(err.contains("phones"), "{err}");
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
