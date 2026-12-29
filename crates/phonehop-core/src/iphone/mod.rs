//! A backup of an iPhone that Finder, the Apple Devices app, iTunes or `idevicebackup2` made, with
//! or without a password. phonehop only reads it, and never writes anything into its folder.
//!
//! `Manifest.db` lists the files. Each lies in a folder of two hex digits under a name of 40,
//! the hash of where it was on the iPhone. The layout is the same from iOS 10.2 on.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::checksum::sha256;
use crate::format::Password;
use crate::iphone::database::Database;
use crate::iphone::keys::ClassKeys;
use crate::iphone::record::Record;
use crate::iphone::stored_file::StoredFile;
use crate::plist::{self, Value};
use crate::stop::StopFlag;
use crate::{Error, Result};

pub mod database;
mod keys;
#[cfg(any(test, feature = "fake"))]
pub mod made_up;
pub mod places;
mod record;
pub mod stored_file;
pub mod styled_text;
#[cfg(any(test, feature = "fake"))]
pub mod test_backup;
mod wal;

/// Where contacts, messages, calls and calendars are.
pub const HOME: &str = "HomeDomain";
/// Where the photos are.
pub const CAMERA_ROLL: &str = "CameraRollDomain";
/// Where the files of messages are.
pub const MEDIA: &str = "MediaDomain";

/// What anybody can read without the password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub encrypted: bool,
    /// "iPhone 8"; "iPhone" when the backup does not say it.
    pub model: String,
    /// The version of iOS: "15.3.1".
    pub ios: String,
    /// Seconds since 1970.
    pub made_at: Option<u64>,
    /// False: it was interrupted.
    pub finished: bool,
    /// Tells this backup from others. Not the number of the iPhone, which is personal.
    pub id: String,
}

/// A small list of the folder. They hold at most a few MB: the icons of apps.
const MOST_IN_A_LIST: u64 = 64 * 1024 * 1024;

/// Never through a link, as every file of a backup, and never from a pipe, which could wait or
/// write for ever.
fn list(folder: &Path, name: &str) -> Result<Value> {
    let path = folder.join(name);
    let problem = |problem: String| Error::File {
        path: path.clone(),
        problem,
    };
    let about = std::fs::symlink_metadata(&path).map_err(|e| problem(e.to_string()))?;
    if !about.is_file() {
        return Err(problem("it is not a file".into()));
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(&path).map_err(|e| problem(e.to_string()))?;
    let read = file.take(MOST_IN_A_LIST + 1).read_to_end(&mut bytes);
    read.map_err(|e| problem(e.to_string()))?;
    if bytes.len() as u64 > MOST_IN_A_LIST {
        return Err(problem("it is too large for what it should be".into()));
    }
    plist::read(&bytes).map_err(|e| problem(e.to_string()))
}

/// Whether this folder is the backup of an iPhone. False also when it cannot be looked into.
pub fn is_backup(folder: &Path) -> bool {
    let has = |name: &str| folder.join(name).is_file();
    has("Manifest.db") && has("Manifest.plist")
}

impl Facts {
    fn of(folder: &Path, manifest: &Value) -> Facts {
        // The computer writes these two; without them the backup can still be read.
        let info = list(folder, "Info.plist").unwrap_or(Value::Null);
        let status = list(folder, "Status.plist").unwrap_or(Value::Null);
        let phone = manifest.get("Lockdown").unwrap_or(&Value::Null);
        let text = |of: &Value, name: &str| {
            let text = of.get(name).and_then(Value::text);
            text.filter(|t| !t.is_empty()).map(str::to_string)
        };
        let date = |of: &Value, name: &str| match of.get(name) {
            Some(Value::Date(secs)) => u64::try_from(*secs).ok(),
            _ => None,
        };
        let made_at = date(&info, "Last Backup Date").or_else(|| date(&status, "Date"));
        let number = text(phone, "UniqueDeviceID").unwrap_or_default();
        let state = text(&status, "SnapshotState");
        Facts {
            encrypted: manifest.get("IsEncrypted") == Some(&Value::Bool(true)),
            model: text(&info, "Product Name").unwrap_or_else(|| "iPhone".into()),
            ios: text(phone, "ProductVersion").unwrap_or_default(),
            made_at,
            finished: state.is_none_or(|s| s == "finished"),
            id: sha256(format!("{number}|{}", made_at.unwrap_or(0)).as_bytes())[..32].into(),
        }
    }

    pub fn read(folder: &Path) -> Result<Facts> {
        Ok(Facts::of(folder, &list(folder, "Manifest.plist")?))
    }

    /// What is known of a backup whose own list cannot be read.
    pub fn beside(folder: &Path) -> Facts {
        Facts::of(folder, &Value::Null)
    }
}

struct Entry {
    /// Its name in the backup: 40 hex digits.
    name: String,
    /// None: damaged.
    record: Option<Record>,
}

pub struct IphoneBackup {
    folder: PathBuf,
    facts: Facts,
    keys: Option<ClassKeys>,
    /// By domain and path: only those that phonehop may need.
    files: BTreeMap<(String, String), Entry>,
    stop: StopFlag,
}

/// A backup has some 100,000 files, most of them of apps.
fn may_need(domain: &str, path: &str) -> bool {
    match domain {
        HOME => [
            "Library/AddressBook/",
            "Library/CallHistoryDB/",
            "Library/Calendar/",
            "Library/SMS/",
            "Library/Accounts/",
        ]
        .iter()
        .any(|folder| path.starts_with(folder)),
        CAMERA_ROLL => path.starts_with("Media/"),
        MEDIA => path.starts_with("Library/SMS/"),
        _ => false,
    }
}

impl IphoneBackup {
    /// With a wrong password this is `WrongPassword`, before any file is read.
    pub fn open(
        folder: &Path,
        password: Option<&Password>,
        stop: &StopFlag,
    ) -> Result<IphoneBackup> {
        // The user's own path may be a link, or lead through one; nothing in the backup may.
        let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
        let manifest = list(&folder, "Manifest.plist")?;
        let mut backup = IphoneBackup {
            facts: Facts::of(&folder, &manifest),
            folder,
            keys: None,
            files: BTreeMap::new(),
            stop: stop.clone(),
        };
        let mut key = None;
        if backup.facts.encrypted {
            let password = password.ok_or_else(|| {
                Error::Usage("this iPhone backup is encrypted; a password is needed".into())
            })?;
            let of = |name: &str| manifest.get(name).and_then(Value::data);
            let keys = ClassKeys::unlock(of("BackupKeyBag").unwrap_or_default(), password)?;
            key = of("ManifestKey").map(|k| keys.file_key(k)).transpose()?;
            backup.keys = Some(keys);
        }
        let index = StoredFile::open(&backup.folder.join("Manifest.db"), key.as_ref())?;
        let index = Database::read("the list of files", index, None, stop)?;
        let columns = ["fileID", "domain", "relativePath", "flags", "file"];
        index.each_of_main("Files", &columns, |row| {
            const FILE: i64 = 1;
            let (name, domain, path) = (
                row.text("fileID"),
                row.text("domain"),
                row.text("relativePath"),
            );
            // The name becomes a path of this computer.
            let is_name = name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit());
            if row.int("flags") == Some(FILE) && is_name && may_need(&domain, &path) {
                let record = record::read(row.bytes("file"));
                backup.files.insert((domain, path), Entry { name, record });
            }
            Ok(())
        })?;
        Ok(backup)
    }

    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    /// `Stopped` when the user wants it: for long work that reads no database.
    pub fn look_for_a_stop(&self) -> Result<()> {
        match self.stop.is_set() {
            true => Err(Error::Stopped),
            false => Ok(()),
        }
    }

    fn entry(&self, domain: &str, path: &str) -> Option<&Entry> {
        self.files.get(&(domain.to_string(), path.to_string()))
    }

    pub fn has(&self, domain: &str, path: &str) -> bool {
        self.entry(domain, path).is_some()
    }

    /// The paths in this folder and below, in order.
    pub fn below<'a>(&'a self, domain: &str, folder: &'a str) -> impl Iterator<Item = &'a str> {
        let from = (domain.to_string(), folder.to_string());
        let domain = domain.to_string();
        let files = self.files.range(from..);
        files
            .map(|((d, path), _)| (d, path.as_str()))
            .take_while(move |(d, path)| **d == domain && path.starts_with(folder))
            .map(|(_, path)| path)
    }

    /// When the iPhone last changed it; 0: unknown.
    pub fn modified(&self, domain: &str, path: &str) -> u64 {
        let record = self.entry(domain, path).and_then(|e| e.record.as_ref());
        record.map_or(0, |r| r.modified)
    }

    fn place(&self, entry: &Entry) -> PathBuf {
        self.folder.join(&entry.name[..2]).join(&entry.name)
    }

    /// About how large a file is, without opening it; None when it is not there.
    pub fn stored_bytes(&self, domain: &str, path: &str) -> Option<u64> {
        let place = self.place(self.entry(domain, path)?);
        let about = std::fs::symlink_metadata(place).ok()?;
        about.is_file().then_some(about.len())
    }

    pub fn open_file(&self, domain: &str, path: &str) -> Result<StoredFile> {
        let missing = || Error::Format("a file of the iPhone backup is missing".into());
        let entry = self.entry(domain, path).ok_or_else(missing)?;
        let wrapped = match (&self.keys, &entry.record) {
            (None, _) => None,
            (Some(_), Some(record)) => record.key.as_deref(),
            (Some(_), None) => {
                let why = "what the iPhone backup says about a file is damaged";
                return Err(Error::Format(why.into()));
            }
        };
        let key = match (&self.keys, wrapped) {
            (Some(keys), Some(wrapped)) => Some(keys.file_key(wrapped)?),
            _ => None,
        };
        StoredFile::open(&self.place(entry), key.as_ref())
    }

    /// None when the backup has no such file. `name`: what it holds, for messages.
    pub fn database(&self, name: &str, domain: &str, path: &str) -> Result<Option<Database>> {
        if !self.has(domain, path) {
            return Ok(None);
        }
        let log = format!("{path}-wal");
        let log = match self.has(domain, &log) {
            true => Some(self.open_file(domain, &log)?),
            false => None,
        };
        let file = self.open_file(domain, path)?;
        Database::read(name, file, log, &self.stop).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::test_backup::TestBackup;
    use super::*;

    const PHOTO: &str = "Media/DCIM/100APPLE/IMG_0001.HEIC";

    fn backup() -> TestBackup {
        TestBackup::new()
            .file(CAMERA_ROLL, PHOTO, b"photo", 1_700_000_000)
            .file(CAMERA_ROLL, "Media/DCIM/101APPLE/IMG_0002.MOV", b"", 5)
            .file("AppDomain-com.example", "Documents/x", b"x", 1)
            .database(
                HOME,
                "Library/SMS/sms.db",
                "CREATE TABLE message(text); INSERT INTO message VALUES ('hi');",
            )
    }

    fn open(folder: &Path, password: Option<&str>) -> Result<IphoneBackup> {
        let password = password.map(Password::new);
        IphoneBackup::open(folder, password.as_ref(), &StopFlag::default())
    }

    #[test]
    fn a_plain_and_an_encrypted_backup_read_the_same() {
        for password in [None, Some("pw")] {
            let tmp = tempfile::tempdir().unwrap();
            backup().password(password).write(tmp.path());
            assert!(is_backup(tmp.path()));
            let facts = Facts::read(tmp.path()).unwrap();
            assert_eq!(
                (facts.ios.as_str(), facts.model.as_str()),
                ("18.5", "iPhone 8")
            );
            assert_eq!(
                (facts.encrypted, facts.finished),
                (password.is_some(), true)
            );
            let b = open(tmp.path(), password).unwrap();
            let mut photo = Vec::new();
            b.open_file(CAMERA_ROLL, PHOTO)
                .unwrap()
                .read_to_end(&mut photo)
                .unwrap();
            assert_eq!(photo, b"photo");
            assert_eq!(b.modified(CAMERA_ROLL, PHOTO), 1_700_000_000);
            assert_eq!(b.below(CAMERA_ROLL, "Media/DCIM/").count(), 2);
            assert!(!b.has("AppDomain-com.example", "Documents/x"));
            let messages = b
                .database("the messages", HOME, "Library/SMS/sms.db")
                .unwrap();
            let mut texts = Vec::new();
            messages
                .unwrap()
                .each("message", &["text"], |r| {
                    texts.push(r.text("text"));
                    Ok(())
                })
                .unwrap();
            assert_eq!(texts, ["hi"]);
            assert!(
                b.database("x", HOME, "Library/SMS/none.db")
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn a_wrong_or_missing_password() {
        let tmp = tempfile::tempdir().unwrap();
        backup().password(Some("pw")).write(tmp.path());
        assert!(matches!(
            open(tmp.path(), Some("PW")),
            Err(Error::WrongPassword)
        ));
        assert!(matches!(open(tmp.path(), None), Err(Error::Usage(_))));
    }

    /// Looking for backups in a folder is enough to read these lists.
    #[cfg(unix)]
    #[test]
    fn a_list_that_is_a_link_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, other) = (tmp.path().join("one"), tmp.path().join("other"));
        for folder in [&one, &other] {
            std::fs::create_dir(folder).unwrap();
            backup().write(folder);
        }
        let info = one.join("Info.plist");
        std::fs::remove_file(&info).unwrap();
        std::os::unix::fs::symlink(other.join("Info.plist"), &info).unwrap();
        assert_eq!(Facts::read(&one).unwrap().model, "iPhone");
        let manifest = one.join("Manifest.plist");
        std::fs::remove_file(&manifest).unwrap();
        std::os::unix::fs::symlink(other.join("Manifest.plist"), &manifest).unwrap();
        let e = Facts::read(&one).unwrap_err().to_string();
        assert!(e.contains("not a file"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn a_list_that_is_a_pipe_does_not_hold_phonehop_up() {
        let tmp = tempfile::tempdir().unwrap();
        backup().write(tmp.path());
        let info = tmp.path().join("Info.plist");
        std::fs::remove_file(&info).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&info).status();
        assert!(made.unwrap().success());
        let (send, facts) = std::sync::mpsc::channel();
        let folder = tmp.path().to_path_buf();
        std::thread::spawn(move || send.send(Facts::read(&folder)));
        let soon = std::time::Duration::from_secs(5);
        let facts = facts.recv_timeout(soon).expect("it waits for the pipe");
        assert_eq!(facts.unwrap().model, "iPhone");
    }

    #[test]
    fn a_list_that_is_too_large_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        backup().write(tmp.path());
        let manifest = tmp.path().join("Manifest.plist");
        let file = std::fs::OpenOptions::new().write(true).open(manifest);
        file.unwrap().set_len(MOST_IN_A_LIST + 1).unwrap();
        let e = Facts::read(tmp.path()).unwrap_err().to_string();
        assert!(e.contains("too large"), "{e}");
    }

    /// Finder's folder can be a link to another disk. Where it leads is looked up once: a link
    /// that is changed later does not mix two backups.
    #[cfg(unix)]
    #[test]
    fn a_backup_can_be_named_by_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, link) = (tmp.path().join("one"), tmp.path().join("link"));
        std::fs::create_dir(&one).unwrap();
        backup().write(&one);
        std::os::unix::fs::symlink(&one, &link).unwrap();
        let b = open(&link, None).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(tmp.path(), &link).unwrap();
        let mut photo = Vec::new();
        let mut file = b.open_file(CAMERA_ROLL, PHOTO).unwrap();
        file.read_to_end(&mut photo).unwrap();
        assert_eq!(photo, b"photo");
        assert!(b.stored_bytes(CAMERA_ROLL, PHOTO).is_some());
    }

    /// Not an empty backup: somebody could give the iPhone away after that.
    #[test]
    fn a_list_without_its_table_is_not_an_empty_list() {
        let tmp = tempfile::tempdir().unwrap();
        backup().write(tmp.path());
        let index = rusqlite::Connection::open(tmp.path().join("Manifest.db")).unwrap();
        index
            .execute_batch("ALTER TABLE Files RENAME TO Files2;")
            .unwrap();
        drop(index);
        let e = open(tmp.path(), None).err().unwrap().to_string();
        assert!(e.contains("the list of files in this iPhone"), "{e}");
        assert!(e.contains("does not know the layout"), "{e}");
    }

    /// The names of files come from the backup: they never lead out of it.
    #[test]
    fn a_name_that_leads_elsewhere_is_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        backup().write(tmp.path());
        let index = rusqlite::Connection::open(tmp.path().join("Manifest.db")).unwrap();
        for (i, bad) in ["../../../../../../etc/passwd", "/etc/passwd", "", "zz"]
            .iter()
            .enumerate()
        {
            let sql = "INSERT INTO Files VALUES (?1, 'CameraRollDomain', ?2, 1, NULL)";
            index
                .execute(sql, (bad, format!("Media/DCIM/{i}")))
                .unwrap();
        }
        drop(index);
        let b = open(tmp.path(), None).unwrap();
        assert_eq!(b.below(CAMERA_ROLL, "Media/DCIM/").count(), 2);
    }
}
