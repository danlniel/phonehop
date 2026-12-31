//! The files of the Android app SMS Backup & Restore: messages in one, calls in another. Its maker
//! documents them, and other apps write the same form.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use zip::ZipArchive;
use zip::result::ZipError;

use crate::sms_backup::records::{Ended, Head, Record};
use crate::stop::StopFlag;
use crate::{Error, Result};

#[cfg(any(test, feature = "fake"))]
pub mod made_up;
pub mod records;
mod tags;

pub use records::{Data, Kind};

/// Looked into in one folder. The app adds one or two files each time.
pub const MOST_FILES: usize = 5000;
/// What the app writes before the first tag, and where.
const REMARK: &[u8] = b"File Created By SMS Backup & Restore";
const REMARK_WITHIN: u64 = 1024;
/// The list of the files inside a ZIP file of the app is one line long.
const LONGEST_LIST: u32 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    NeedsPassword,
    Utf16,
    Damaged,
    /// The system of this computer says no, or the drive is gone.
    NotOpened,
}

impl Unreadable {
    pub fn message(self) -> &'static str {
        match self {
            Unreadable::NeedsPassword => {
                "it has a password, which phonehop cannot use: unpack it with a program that opens such ZIP files (7-Zip, for example), or make a backup without a password in the app"
            }
            Unreadable::Utf16 => "it is not UTF-8: save it as UTF-8 in a text editor",
            Unreadable::Damaged => "it is damaged",
            Unreadable::NotOpened => "this computer could not open it",
        }
    }
}

/// One file of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    pub path: PathBuf,
    pub head: Head,
    pub bytes: u64,
    changed_at: Option<SystemTime>,
}

/// The files that are read together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The newest first.
    pub files: Vec<BackupFile>,
    /// Files of the app that phonehop cannot read, by their names.
    pub unreadable: Vec<(String, Unreadable)>,
    /// There are more than `MOST_FILES`: the first ones by name were not looked into.
    pub more: bool,
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

impl BackupFile {
    pub fn name(&self) -> String {
        name_of(&self.path)
    }

    /// Reads all of it. See `records::each`.
    pub fn each(
        &self,
        files: bool,
        stop: &StopFlag,
        each: &mut dyn FnMut(Record) -> Result<()>,
    ) -> Result<Ended> {
        let meta = std::fs::metadata(&self.path)?;
        if meta.len() != self.bytes || meta.modified().ok() != self.changed_at {
            return Err(Error::Usage(format!(
                "{} has changed since phonehop looked at it; run this again",
                self.path.display()
            )));
        }
        // Among hundreds of files, somebody has to know which one.
        let named = |why: &str| Error::Format(format!("{}: {why}", self.name()));
        match open(&self.path, |from| records::each(from, files, stop, each)) {
            Ok(Ok(ended)) => Ok(ended),
            Ok(Err(why)) => Err(named(why.message())),
            Err(Error::Format(why)) => Err(named(&why)),
            Err(e) => Err(e),
        }
    }
}

/// Whether a ZIP file lists only a few files. Its reader takes the whole list into memory.
fn has_a_short_list(file: &mut File) -> std::io::Result<bool> {
    /// The end of the list, and the longest remark after it.
    const END: u64 = 22 + 65_535;
    let size = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(size.saturating_sub(END)))?;
    let mut end = Vec::new();
    file.take(END).read_to_end(&mut end)?;
    let at = end.windows(4).rposition(|w| w == b"PK\x05\x06");
    let of_list = at.and_then(|at| end.get(at + 12..at + 16));
    let bytes = of_list.map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    Ok(bytes.is_some_and(|b| b <= LONGEST_LIST))
}

/// Gives `read` the XML of a file, also from inside a ZIP file.
fn open<T>(
    path: &Path,
    read: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<std::result::Result<T, Unreadable>> {
    let mut file = File::open(path)?;
    let mut first = Vec::new();
    (&mut file).take(4).read_to_end(&mut first)?;
    if first.starts_with(b"\xff\xfe") || first.starts_with(b"\xfe\xff") {
        return Ok(Err(Unreadable::Utf16));
    }
    file.seek(SeekFrom::Start(0))?;
    if first != b"PK\x03\x04" {
        return read(&mut file).map(Ok);
    }
    if !has_a_short_list(&mut file)? {
        return Ok(Err(Unreadable::Damaged));
    }
    let of_zip = |e| match e {
        ZipError::Io(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => Err(Error::Io(e)),
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => Ok(Unreadable::NeedsPassword),
        _ => Ok(Unreadable::Damaged),
    };
    let mut zip = match ZipArchive::new(file) {
        Ok(zip) => zip,
        Err(e) => return of_zip(e).map(Err),
    };
    let is_xml = |i: &usize| zip.name_for_index(*i).is_some_and(|n| ends_with(n, ".xml"));
    let Some(at) = (0..zip.len()).find(is_xml) else {
        return read(&mut std::io::empty()).map(Ok);
    };
    match zip.by_index(at) {
        Ok(mut xml) => read(&mut xml).map(Ok),
        Err(e) => of_zip(e).map(Err),
    }
}

fn ends_with(name: &str, ending: &str) -> bool {
    let end = name.len().checked_sub(ending.len());
    end.and_then(|at| name.get(at..))
        .is_some_and(|e| e.eq_ignore_ascii_case(ending))
}

/// The name of a file that the app may have written. Nothing of the file is read: on a drive of a
/// cloud, that would download it.
pub fn has_a_name_of_the_app(name: &str) -> bool {
    [".xml", ".xml.zip"].iter().any(|e| ends_with(name, e))
}

/// A name that the app itself gives: `sms-….xml`, `calls-….xml.zip`.
fn is_named_by_the_app(name: &str) -> bool {
    let begins = |with: &str| {
        name.get(..with.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(with))
    };
    has_a_name_of_the_app(name) && (begins("sms-") || begins("calls-"))
}

enum Seen {
    Ours(BackupFile),
    Unreadable(Unreadable),
    Other,
}

fn see(path: &Path) -> Result<Seen> {
    let stop = StopFlag::default();
    let mut begins = Vec::new();
    let head = open(path, |from| {
        // An error comes again with the next bytes.
        let _ = from.take(REMARK_WITHIN).read_to_end(&mut begins);
        records::head(&mut begins.as_slice().chain(from), &stop)
    });
    let head = match head {
        Ok(Ok(Some(head))) => head,
        // Another XML file can break the rules of this one. But one of the app has lost its first
        // tag, and with it all that is in it.
        Ok(Ok(None)) | Err(Error::Format(_)) => {
            let ours = is_named_by_the_app(&name_of(path))
                || begins.windows(REMARK.len()).any(|w| w == REMARK);
            return Ok(match ours {
                true => Seen::Unreadable(Unreadable::Damaged),
                false => Seen::Other,
            });
        }
        Ok(Err(why)) => return Ok(Seen::Unreadable(why)),
        Err(e) => return Err(e),
    };
    let meta = std::fs::metadata(path)?;
    Ok(Seen::Ours(BackupFile {
        path: path.into(),
        head,
        bytes: meta.len(),
        changed_at: meta.modified().ok(),
    }))
}

/// What of the app is at `path`: a file, or a folder with files. None: nothing.
pub fn look(path: &Path) -> Result<Option<Found>> {
    let mut found = Found::default();
    let mut paths = Vec::new();
    let in_a_folder = path.is_dir();
    if in_a_folder {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let ours = has_a_name_of_the_app(&entry.file_name().to_string_lossy());
            if ours && entry.path().is_file() {
                paths.push(entry.path());
            }
        }
        paths.sort();
        // Their names have the date, so the newest stay.
        let too_many = paths.len().saturating_sub(MOST_FILES);
        found.more = too_many > 0;
        paths.drain(..too_many);
    } else {
        paths.push(path.into());
    }
    for path in &paths {
        let seen = match see(path) {
            // One closed file in a folder does not keep the others back.
            Err(Error::Io(_)) if in_a_folder => Seen::Unreadable(Unreadable::NotOpened),
            seen => seen?,
        };
        match seen {
            Seen::Ours(file) => found.files.push(file),
            // The app writes no UTF-16. In a folder, that is a file of another program.
            Seen::Unreadable(Unreadable::Utf16)
                if in_a_folder && !is_named_by_the_app(&name_of(path)) => {}
            Seen::Unreadable(why) => found.unreadable.push((name_of(path), why)),
            Seen::Other => {}
        }
    }
    // Of an entry that several files have, the newest one says whether it was read.
    let newest_first = |f: &BackupFile| (std::cmp::Reverse(f.head.made_at), f.path.clone());
    found.files.sort_by_key(newest_first);
    let nothing = found.files.is_empty() && found.unreadable.is_empty();
    Ok((!nothing).then_some(found))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(file: &BackupFile) -> Result<Ended> {
        file.each(false, &StopFlag::default(), &mut |_| Ok(()))
    }

    #[test]
    fn a_file_or_a_folder_with_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, at) = (tmp.path(), |name: &str| tmp.path().join(name));
        assert_eq!(look(dir).unwrap(), None);
        made_up::write(dir, 2, 1).unwrap();
        let older = made_up::messages(1, 0).replace("1767232800000", "1");
        std::fs::write(at("Archive.XML"), &older).unwrap();
        std::fs::write(at("sms-1.xml.zip"), made_up::zipped("sms-1.xml", &older)).unwrap();
        // Nothing of the app.
        std::fs::write(at("other.xml"), "<!DOCTYPE html><html/>").unwrap();
        std::fs::write(at("utf16.xml"), b"\xff\xfe<\0a\0").unwrap();
        std::fs::write(at("notes.txt"), &older).unwrap();
        std::fs::create_dir(at("folder.xml")).unwrap();

        let found = look(dir).unwrap().unwrap();
        let names: Vec<String> = found.files.iter().map(BackupFile::name).collect();
        let newest = ["calls-20260101020000.xml", "sms-20260101020000.xml"];
        assert_eq!(
            names,
            [newest[0], newest[1], "Archive.XML", "sms-1.xml.zip"]
        );
        assert!(found.unreadable.is_empty() && !found.more);
        let counts = found.files.iter().map(|f| entries(f).unwrap());
        let counts: Vec<_> = counts.map(|e| (e.whole, e.entries)).collect();
        assert_eq!(counts, [(true, 2), (true, 3), (true, 1), (true, 1)]);

        let one = look(&at("sms-1.xml.zip")).unwrap().unwrap();
        assert_eq!(one.files, found.files[3..]);
        assert_eq!(look(&at("other.xml")).unwrap(), None);
        // The one that somebody names says what is wrong with it.
        let utf16 = look(&at("utf16.xml")).unwrap().unwrap();
        assert_eq!(utf16.unreadable, [("utf16.xml".into(), Unreadable::Utf16)]);
        assert!(look(&at("gone.xml")).is_err());
    }

    /// The mark of a password, in the entry and in the list of a ZIP file.
    fn with_a_password(mut zip: Vec<u8>) -> Vec<u8> {
        zip[6] |= 1;
        let list = zip.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        zip[list + 8] |= 1;
        zip
    }

    #[test]
    fn a_zip_file_that_cannot_be_read_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let zip = made_up::zipped("sms.xml", &made_up::messages(50, 0));
        let path = tmp.path().join("sms.xml.zip");
        let of = |data: &[u8]| {
            std::fs::write(&path, data).unwrap();
            look(&path).unwrap().unwrap()
        };
        let why = |data: &[u8]| of(data).unreadable[0].1;
        assert_eq!(
            why(&with_a_password(zip.clone())),
            Unreadable::NeedsPassword
        );
        assert_eq!(why(&zip[..zip.len() / 2]), Unreadable::Damaged);
        let mut long = zip.clone();
        let end = long.len() - 10;
        long[end..end + 4].copy_from_slice(&(LONGEST_LIST + 1).to_le_bytes());
        assert_eq!(why(&long), Unreadable::Damaged);

        // Damage in the middle: what is before it counts, and the file says that it is not whole.
        let mut wrong = zip.clone();
        let middle = zip.len() / 2;
        wrong[middle..middle + 40].fill(0x55);
        let ended = entries(&of(&wrong).files[0]).unwrap();
        assert!(!ended.whole && ended.entries < 50, "{ended:?}");
        // Nothing but the checksum is wrong.
        let mut sum = zip.clone();
        let list = zip.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        sum[list + 16] ^= 1;
        let ended = entries(&of(&sum).files[0]).unwrap();
        assert_eq!((ended.whole, ended.entries), (false, 50));
        assert_eq!(entries(&of(&zip).files[0]).unwrap().entries, 50);
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_file_in_a_folder_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        made_up::write(tmp.path(), 1, 0).unwrap();
        let closed = tmp.path().join("sms-2.xml");
        std::fs::write(&closed, made_up::messages(1, 0)).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&closed).is_ok() {
            return; // root opens everything
        }
        let found = look(tmp.path()).unwrap().unwrap();
        assert_eq!(found.files.len(), 2);
        let closed_one = ("sms-2.xml".into(), Unreadable::NotOpened);
        assert_eq!(found.unreadable, [closed_one]);
        assert!(look(&closed).is_err());
    }

    /// Without its first tag a file of the app is damaged, and others would miss it. One of
    /// another program is nobody's business.
    #[test]
    fn a_damaged_file_of_the_app_is_named_in_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        made_up::write(tmp.path(), 1, 0).unwrap();
        let no_first_tag = made_up::messages(2, 0).replace("<smses ", "<sm\"ses ");
        std::fs::write(at("sms-1.xml"), "").unwrap();
        std::fs::write(at("Calls-2.xml.ZIP"), "<!DOCTYPE x>").unwrap();
        std::fs::write(at("copy.xml"), &no_first_tag).unwrap();
        std::fs::write(at("copy.xml.zip"), made_up::zipped("x.xml", &no_first_tag)).unwrap();
        std::fs::write(at("sms-3.xml"), b"\xff\xfe<\0a\0").unwrap();
        // Of others: one with a name that only begins alike, and one that talks about the app.
        std::fs::write(at("smsbackup.xml"), "<html/>").unwrap();
        std::fs::write(at("page.xml"), "<html>SMS Backup & Restore</html>").unwrap();
        std::fs::write(at("empty.xml"), "").unwrap();
        std::fs::write(at("utf16.xml"), b"\xff\xfe<\0a\0").unwrap();

        let found = look(tmp.path()).unwrap().unwrap();
        assert_eq!(found.files.len(), 2);
        let named = |name: &str, why| (name.to_string(), why);
        assert_eq!(
            found.unreadable,
            [
                named("Calls-2.xml.ZIP", Unreadable::Damaged),
                named("copy.xml", Unreadable::Damaged),
                named("copy.xml.zip", Unreadable::Damaged),
                named("sms-1.xml", Unreadable::Damaged),
                named("sms-3.xml", Unreadable::Utf16),
            ]
        );
        // The same when somebody names the file.
        let alone = look(&at("sms-1.xml")).unwrap().unwrap();
        assert_eq!(alone.unreadable, [named("sms-1.xml", Unreadable::Damaged)]);
        assert_eq!(look(&at("empty.xml")).unwrap(), None);
    }

    #[test]
    fn a_file_that_declares_a_document_type_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sms-1.xml");
        let xml = made_up::messages(2, 0);
        std::fs::write(&path, xml.replacen("<sms ", "<!DOCTYPE x><sms ", 1)).unwrap();
        let found = look(&path).unwrap().unwrap();
        let e = entries(&found.files[0]).unwrap_err().to_string();
        assert!(e.contains("sms-1.xml: it declares a document type"), "{e}");
    }

    #[test]
    fn a_file_that_changed_since_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        made_up::write(tmp.path(), 1, 0).unwrap();
        let path = tmp.path().join("calls-20260101020000.xml");
        let found = look(&path).unwrap().unwrap();
        std::fs::write(&path, made_up::calls(2)).unwrap();
        let e = entries(&found.files[0]).unwrap_err().to_string();
        assert!(e.contains("has changed since"), "{e}");
    }
}
