//! The files of the Android app SMS Backup & Restore: messages in one, calls in another. Its maker
//! documents them, and other apps write the same form.

use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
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
/// Read of a ZIP file to find out what is in it. The list of one from the app is one line long;
/// after it a remark of 64 KiB can follow.
const MOST_FOR_THE_LIST: u64 = 192 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    NeedsPassword,
    Utf16,
    /// A ZIP file with Deflate64, say, as Windows makes large ones.
    PackedOtherwise,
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
            Unreadable::PackedOtherwise => {
                "it is packed in a way that phonehop cannot read: unpack it with a program that opens such ZIP files (7-Zip, for example)"
            }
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
    /// In a ZIP file there can be several, and only the first is read.
    pub xml_files: usize,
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

    /// Not what was counted: another program writes to it.
    pub fn has_changed(&self) -> Error {
        Error::Usage(format!(
            "{} has changed since phonehop looked at it; run this again",
            self.path.display()
        ))
    }

    fn is_the_same(&self) -> Result<()> {
        let meta = std::fs::metadata(&self.path)?;
        match meta.len() == self.bytes && meta.modified().ok() == self.changed_at {
            true => Ok(()),
            false => Err(self.has_changed()),
        }
    }

    /// Reads all of it. See `records::each`.
    pub fn each(
        &self,
        files: bool,
        stop: &StopFlag,
        each: &mut dyn FnMut(Record) -> Result<()>,
    ) -> Result<Ended> {
        self.is_the_same()?;
        // Among hundreds of files, somebody has to know which one.
        let named = |why: &str| Error::Format(format!("{}: {why}", self.name()));
        match open(&self.path, |from, _| records::each(from, files, stop, each)) {
            // It takes a while, and somebody can have written to it.
            Ok(Ok(ended)) => self.is_the_same().map(|()| ended),
            Ok(Err(why)) => Err(named(why.message())),
            Err(Error::Format(why)) => Err(named(&why)),
            Err(e) => Err(e),
        }
    }
}

/// A ZIP file. Its reader takes the whole list of files into memory, and looks for the end of the
/// list from the end of the file on, further and further: what the file says of itself can be made
/// up. So only so many bytes are there until the list is read.
struct Listed {
    file: File,
    left: Rc<Cell<u64>>,
}

impl Read for Listed {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        let left = self.left.get();
        let n = (&mut self.file).take(left).read(to)?;
        self.left.set(left - n as u64);
        Ok(n)
    }
}

impl Seek for Listed {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

/// macOS packs a file of its own beside each one: `__MACOSX/._sms-1.xml`.
fn is_xml(name: &str) -> bool {
    let last = name.rsplit('/').next().unwrap_or_default();
    ends_with(last, ".xml") && !last.starts_with("._")
}

/// Gives `read` the XML of a file, also from inside a ZIP file, and how many XML files there are:
/// it is the first of them.
fn open<T>(
    path: &Path,
    read: impl FnOnce(&mut dyn Read, usize) -> Result<T>,
) -> Result<std::result::Result<T, Unreadable>> {
    let mut file = File::open(path)?;
    let mut first = Vec::new();
    (&mut file).take(4).read_to_end(&mut first)?;
    if first.starts_with(b"\xff\xfe") || first.starts_with(b"\xfe\xff") {
        return Ok(Err(Unreadable::Utf16));
    }
    file.seek(SeekFrom::Start(0))?;
    if first != b"PK\x03\x04" {
        return read(&mut file, 1).map(Ok);
    }
    let of_zip = |e| match e {
        ZipError::Io(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => Err(Error::Io(e)),
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => Ok(Unreadable::NeedsPassword),
        ZipError::UnsupportedArchive(_) => Ok(Unreadable::PackedOtherwise),
        _ => Ok(Unreadable::Damaged),
    };
    let left = Rc::new(Cell::new(MOST_FOR_THE_LIST));
    let listed = Listed {
        file,
        left: left.clone(),
    };
    let mut zip = match ZipArchive::new(listed) {
        Ok(zip) => zip,
        Err(e) => return of_zip(e).map(Err),
    };
    left.set(u64::MAX);
    let all = 0..zip.len();
    let mut all = all.filter(|i| zip.name_for_index(*i).is_some_and(is_xml));
    let Some(at) = all.next() else {
        return read(&mut std::io::empty(), 0).map(Ok);
    };
    let xml_files = 1 + all.count();
    match zip.by_index(at) {
        Ok(mut xml) => read(&mut xml, xml_files).map(Ok),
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
    let (mut begins, mut xml_files) = (Vec::new(), 0);
    let head = open(path, |from, how_many| {
        xml_files = how_many;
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
        xml_files,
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

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, text) in files {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(*name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// Somebody packed the files of a night into one. The first is read.
    #[test]
    fn a_zip_file_says_how_many_it_has() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("both.xml.zip");
        let (texts, calls) = (made_up::messages(2, 0), made_up::calls(1));
        let of = |files: &[(&str, &str)]| {
            std::fs::write(&path, zip_of(files)).unwrap();
            look(&path).unwrap().unwrap().files.remove(0)
        };
        let both = of(&[
            ("read.me", "x"),
            ("a/sms-1.xml", &texts),
            ("a/calls-1.XML", &calls),
        ]);
        assert_eq!((both.head.kind, both.xml_files), (Kind::Messages, 2));
        // What macOS packs beside each file is none.
        let of_a_mac = of(&[
            ("__MACOSX/a/._sms-1.xml", "x"),
            ("a/._sms-1.xml", "x"),
            ("a/sms-1.xml", &texts),
        ]);
        assert_eq!((of_a_mac.head.count, of_a_mac.xml_files), (Some(2), 1));
    }

    /// The ZIP reader takes the whole list into memory, whatever the end of the file says of it.
    #[test]
    fn a_zip_file_with_a_long_list_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sms-1.xml.zip");
        let texts = made_up::messages(1, 0);
        let names: Vec<String> = (0..4000).map(|n| format!("{n:040}.txt")).collect();
        let of = |zip: &[u8]| {
            std::fs::write(&path, zip).unwrap();
            look(&path).unwrap().unwrap()
        };
        let with = |others: usize| {
            let mut all = vec![("sms-1.xml", texts.as_str())];
            all.extend(names[..others].iter().map(|n| (n.as_str(), "")));
            zip_of(&all)
        };
        assert_eq!(of(&with(500)).files.len(), 1);
        let long = with(4000);
        let refused = [("sms-1.xml.zip".to_string(), Unreadable::Damaged)];
        assert_eq!(of(&long).unreadable, refused);
        // The end says that the list is short, and the one for large files says how long it is.
        let end = long.len() - 22;
        let list_at = u32::from_le_bytes(long[end + 16..end + 20].try_into().unwrap());
        let mut lies = long[..end].to_vec();
        lies.extend(b"PK\x06\x06");
        lies.extend(44_u64.to_le_bytes());
        lies.extend([45, 0, 45, 0]);
        lies.extend([0; 8]);
        lies.extend(4001_u64.to_le_bytes());
        lies.extend(4001_u64.to_le_bytes());
        lies.extend(100_u64.to_le_bytes());
        lies.extend(u64::from(list_at).to_le_bytes());
        lies.extend(b"PK\x06\x07\0\0\0\0");
        lies.extend((end as u64).to_le_bytes());
        lies.extend(1_u32.to_le_bytes());
        lies.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        lies.extend(100_u32.to_le_bytes());
        lies.extend(u32::MAX.to_le_bytes());
        lies.extend([0; 2]);
        assert_eq!(of(&lies).unreadable, refused);
        // The same with a false end in the remark of the true one.
        let mut lies = long.clone();
        lies[end + 20] = 22;
        lies.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        lies.extend(100_u32.to_le_bytes());
        lies.extend((u32::MAX - 1).to_le_bytes());
        lies.extend([0; 2]);
        assert_eq!(of(&lies).unreadable, refused);
    }

    /// Windows packs files over 2 GB with Deflate64. That is no damage.
    #[test]
    fn a_zip_file_packed_in_another_way_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sms-1.xml.zip");
        let zip = made_up::zipped("sms-1.xml", &made_up::messages(1, 0));
        let list = zip.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        for method in [9, 14] {
            let mut other = zip.clone();
            (other[8], other[list + 10]) = (method, method);
            std::fs::write(&path, other).unwrap();
            let (_, why) = look(&path).unwrap().unwrap().unreadable.remove(0);
            assert!(why.message().contains("unpack it"), "{method}: {why:?}");
        }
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

    /// Somebody writes to it while it is read: what came may be half of the old and half of the new.
    #[test]
    fn a_file_that_changes_while_it_is_read_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        made_up::write(tmp.path(), 1, 0).unwrap();
        let path = tmp.path().join("calls-20260101020000.xml");
        let found = look(&path).unwrap().unwrap();
        let mut entries = 0;
        let ended = found.files[0].each(false, &StopFlag::default(), &mut |_| {
            entries += 1;
            std::fs::write(&path, made_up::calls(2)).map_err(Error::Io)
        });
        let e = ended.unwrap_err().to_string();
        assert!(e.contains("has changed since") && entries == 1, "{e}");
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
