//! Cleanup journal (spec §10): every change phonehop makes to a phone is recorded here
//! before it is made, so a later run can undo it after a crash or a pulled cable.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::time::{now_secs, utc_iso};
use crate::{Error, Result, atomic_file, private};

mod phone_lock;
mod restore_log;
mod undo;

pub use phone_lock::{PhoneLock, phone_file_name};
pub use restore_log::{LoggedFile, LoggedStream, RestoreLog, read_log};
pub use undo::{recover, recover_unless_busy, start_stopped_android, undo, undo_now, undo_pending};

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
    /// The Android framework was stopped (`stop`) and must be started again. Recorded before
    /// the new file with device IDs is written, which is removed too.
    FrameworkStopped,
    /// A restore of `backup` is sending files; `log` (in the journal folder) lists them.
    RestoreFiles { backup: String, log: String },
    /// The data of `package` is being replaced.
    AppDataRestore { package: String },
    /// What adb's shell may do was changed (`appops set`); `old` is the mode it had before.
    AppOp {
        package: String,
        op: String,
        old: String,
    },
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
            Change::AppOp { .. } => "app_op",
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
        Journal::new(crate::state_dir::state_dir())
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
        atomic_file::write(&self.file(), |mut out| {
            out.write_all(&serde_json::to_vec_pretty(entries)?)?;
            Ok(out)
        })
    }

    /// Runs `f` on the entries under the journal's lock, and saves them if `f` changed them.
    /// Two phonehop processes (two phones) never lose each other's entries.
    fn locked<T>(&self, f: impl FnOnce(&mut Vec<Value>) -> Result<T>) -> Result<T> {
        private::create_dir_all(&self.dir)?;
        let lock = private::file_options()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    pub(super) const KEY: &str = "verifier_verify_adb_installs";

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

    pub(super) fn raw(dir: &Path) -> Vec<serde_json::Value> {
        serde_json::from_slice(&std::fs::read(dir.join("journal.json")).unwrap()).unwrap()
    }

    /// Entries this version cannot read: a new kind, a known kind without its fields, no
    /// `id` or `serial`, and not even an object.
    pub(super) fn unknown_entries(serial: &str) -> Vec<serde_json::Value> {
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

    pub(super) fn write_raw(dir: &Path, entries: &[serde_json::Value]) {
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
            assert_eq!(
                recover_unless_busy(&dev, &j, &mut |_| {}).unwrap(),
                [expected]
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
            assert!(dev.log().is_empty(), "{:?}", dev.log());
        }
    }
}
