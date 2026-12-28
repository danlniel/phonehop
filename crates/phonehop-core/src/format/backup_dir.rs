use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::crypto::{Password, decrypt_reader, encrypt_writer};
use super::header::Header;
use super::manifest::PartInfo;
use super::part_writer::PartSpec;
use crate::atomic_file::{self, AtomicFile, noise};
use crate::checksum::HashWriter;
use crate::format::Manifest;
use crate::format::part_reader::SeriesReader;
use crate::model::category::CategoryId;
use crate::model::phone::DeviceInfo;
use crate::model::report::Report;
use crate::time::utc_stamp;
use crate::{Error, Result, private};

pub const README_TXT: &str = "\
This folder is a phonehop backup of an Android phone.

Restore it with:   phonehop restore \"<this folder>\"

Without phonehop: every part is a standard tar archive compressed with zstd,
and encrypted with age (passphrase) when its name ends in .age:

  age -d media/0001.0001.tar.zst.age | zstd -d | tar -x     (encrypted)
  zstd -d < media/DCIM.0001.tar.zst | tar -x                 (not encrypted)

In an encrypted backup, the files in media/ and appmedia/ have numbers instead
of the names of folders. The manifest says which folder each number is:

  age -d manifest.json.age

appmedia/ holds what apps keep in Android/media, such as chat photos.

Apps: apps/<package name>/apk.0001.tar.zst holds an app's base.apk and split
APKs (encrypted backups: apps/<number>/apk.0001.tar.zst.age, and the manifest
says which app each number is). Unpack them into an empty folder and install
them together with:   adb install-multiple *.apk
App data, Wi-Fi networks and device IDs are only in encrypted backups.

Check integrity without the password:   sha256sum -c checksums.sha256

header.json says whether the backup is encrypted. manifest.json(.age) lists
everything inside. report.json(.age) says what was backed up, skipped or failed.
";

fn could_not_make(what: &str, path: &Path, e: std::io::Error) -> Error {
    Error::File {
        path: path.to_path_buf(),
        problem: format!("could not make {what}: {e}"),
    }
}

pub struct BackupDir {
    root: PathBuf,
    header: Header,
    password: Option<Password>,
    work_factor: Option<u8>,
}

impl BackupDir {
    pub fn folder_name(info: &DeviceInfo, now: u64) -> String {
        let model: String = info
            .model
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        format!("phonehop_{}Z_{model}", utc_stamp(now))
    }

    /// The folder that backups go into, made if it is missing.
    pub fn make_parent(parent: &Path) -> Result<()> {
        if parent.exists() && !parent.is_dir() {
            return Err(Error::File {
                path: parent.to_path_buf(),
                problem: "this is a file, not a folder: backups go into a folder".into(),
            });
        }
        fs::create_dir_all(parent).map_err(|e| could_not_make("this folder", parent, e))
    }

    pub fn create(
        parent: &Path,
        info: &DeviceInfo,
        now: u64,
        password: Option<Password>,
    ) -> Result<Self> {
        Self::make_parent(parent)?;
        // Two phones of one model, backed up in the same second, get two folders.
        let name = Self::folder_name(info, now);
        let mut n = 1;
        let root = loop {
            let root = match n {
                1 => parent.join(&name),
                n => parent.join(format!("{name}-{n}")),
            };
            match private::create_dir(&root) {
                Ok(()) => break root,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                Err(e) => return Err(could_not_make("the backup's folder", &root, e)),
            }
        };
        let header = Header::new(password.is_some());
        let json = serde_json::to_vec_pretty(&header)?;
        atomic_file::write(&root.join("header.json"), |mut w| {
            w.write_all(&json)?;
            Ok(w)
        })?;
        atomic_file::write(&root.join("README.txt"), |mut w| {
            w.write_all(README_TXT.as_bytes())?;
            Ok(w)
        })?;
        Ok(BackupDir {
            root,
            header,
            password,
            work_factor: None,
        })
    }

    /// A password for a backup that is not encrypted is an error. `header.json` is the only
    /// thing that says "not encrypted", and anyone who can write to the folder can change it:
    /// the user expects a backup only they could have made.
    pub fn open(root: &Path, password: Option<Password>) -> Result<Self> {
        let f = File::open(root.join("header.json")).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Error::Usage(format!(
                "{}: not a phonehop backup (no header.json)",
                root.display()
            )),
            _ => Error::Io(e),
        })?;
        let header: Header = serde_json::from_reader(BufReader::new(f))?;
        header.validate()?;
        if !header.encrypted && password.is_some() {
            return Err(Error::Usage(format!(
                "{}: this backup is not encrypted, but a password was given. If you made it with a password, this is not your backup: do not restore it. If you did not, leave the password out.",
                root.display()
            )));
        }
        Ok(BackupDir {
            root: root.to_path_buf(),
            header,
            password,
            work_factor: None,
        })
    }

    pub fn with_work_factor(mut self, n: u8) -> Self {
        self.work_factor = Some(n);
        self
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn header(&self) -> &Header {
        &self.header
    }
    pub fn password(&self) -> Option<&Password> {
        self.password.as_ref()
    }

    /// Takes `bytes` of the disk until the result is dropped, so that the files a backup
    /// writes last still fit when its parts have filled the disk.
    #[must_use = "the space is given back when this is dropped"]
    pub fn reserve_space(&self, bytes: u64) -> Result<AtomicFile> {
        const BLOCK: usize = 1024 * 1024;
        let mut reserve = AtomicFile::create(&self.root.join("reserve"))?;
        // Real bytes: many file systems give an empty file no space, or compress zeros away.
        let block = noise(BLOCK.min(usize::try_from(bytes).unwrap_or(BLOCK)));
        let mut left = bytes;
        while left > 0 {
            let n = left.min(block.len() as u64);
            reserve.write_all(&block[..n as usize])?;
            left -= n;
        }
        reserve.sync()?;
        Ok(reserve)
    }

    /// The file name of a JSON file in this backup (`.age` added when encrypted).
    pub fn json_name(&self, name: &str) -> String {
        if self.header.encrypted {
            format!("{name}.age")
        } else {
            name.into()
        }
    }

    fn sealed(&self, name: &str) -> PathBuf {
        self.root.join(self.json_name(name))
    }

    /// Whether this JSON file is in the backup; needs no password.
    pub fn has_json(&self, name: &str) -> bool {
        self.sealed(name).is_file()
    }

    fn need_password(&self) -> Result<&Password> {
        self.password
            .as_ref()
            .ok_or_else(|| Error::Usage("this backup is encrypted; a password is needed".into()))
    }

    /// Writes the files that end a backup: the manifest, the checksums of every part, of the
    /// manifest and of the report, and the report. The report gets its name last: a backup
    /// without one was interrupted.
    pub fn finish(&self, manifest: &Manifest, report: &Report) -> Result<()> {
        // Both are ready before one gets its name: with a password that takes a moment, and a
        // stop in it would leave a manifest without a checksum.
        let (manifest_file, manifest_sha) = self.prepare_json("manifest.json", manifest)?;
        let report = self.prepare_json("report.json", report);
        // Also without a report: the manifest is all a restore needs.
        atomic_file::commit(manifest_file)?;
        let (report_file, report_sha) = report?;
        let parts = manifest.parts.iter();
        let mut listed: Vec<(String, String)> =
            parts.map(|p| (p.sha256.clone(), p.path.clone())).collect();
        listed.push((manifest_sha, self.json_name("manifest.json")));
        listed.push((report_sha, self.json_name("report.json")));
        self.write_checksums(&listed)?;
        atomic_file::commit(report_file)
    }

    #[cfg(test)]
    pub fn write_json<T: Serialize>(&self, name: &str, v: &T) -> Result<()> {
        atomic_file::commit(self.prepare_json(name, v)?.0)
    }

    /// Writes a JSON file, whole and on the disk, that only needs its name
    /// (`atomic_file::commit`). Also gives its SHA-256.
    fn prepare_json<T: Serialize>(
        &self,
        name: &str,
        v: &T,
    ) -> Result<(BufWriter<AtomicFile>, String)> {
        let bytes = serde_json::to_vec_pretty(v)?;
        let file = BufWriter::new(AtomicFile::create(&self.sealed(name))?);
        let mut out = HashWriter::new(file);
        if self.header.encrypted {
            let mut sealed = encrypt_writer(out, self.need_password()?, self.work_factor)?;
            sealed.write_all(&bytes)?;
            out = sealed.finish()?;
        } else {
            out.write_all(&bytes)?;
        }
        let (mut file, sha256, _) = out.finish();
        file.flush()?;
        file.get_mut().sync()?;
        Ok((file, sha256))
    }

    pub fn read_json<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        let f = BufReader::new(File::open(self.sealed(name))?);
        if self.header.encrypted {
            let mut r = decrypt_reader(f, self.need_password()?)?;
            let mut buf = Vec::new();
            r.read_to_end(&mut buf)?;
            Ok(serde_json::from_slice(&buf)?)
        } else {
            Ok(serde_json::from_reader(f)?)
        }
    }

    /// The manifest; when it is missing or damaged, the error says which file and what.
    pub fn manifest(&self) -> Result<Manifest> {
        use std::io::ErrorKind::{InvalidData, NotFound, UnexpectedEof};
        self.read_json("manifest.json").map_err(|e| match e {
            Error::Io(io) if io.kind() == NotFound => Error::File {
                path: self.root.clone(),
                problem: "this backup was interrupted before it finished (it has no manifest), so phonehop cannot tell what is in it. Make a new backup.".into(),
            },
            Error::Json(_) | Error::Format(_) => self.damaged("manifest.json", &e),
            Error::Io(ref io) if matches!(io.kind(), InvalidData | UnexpectedEof) => {
                self.damaged("manifest.json", &e)
            }
            e => e,
        })
    }

    fn damaged(&self, name: &str, e: &Error) -> Error {
        Error::File {
            path: self.root.join(self.json_name(name)),
            problem: format!("this file of the backup is damaged ({e})"),
        }
    }

    pub fn report(&self) -> Result<Report> {
        self.read_json("report.json")
    }

    /// The parts of one series, to read them.
    pub fn series<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a> {
        SeriesReader::new(&self.root, parts, self.password())
    }

    pub fn part_spec(
        &self,
        series: &str,
        category: CategoryId,
        level: i32,
        split_bytes: u64,
    ) -> PartSpec {
        PartSpec {
            root: self.root.clone(),
            series: series.into(),
            category,
            level,
            split_bytes,
            password: self.password.clone(),
            work_factor: self.work_factor,
        }
    }

    /// `files`: SHA-256 and path, as `read_checksums` returns them.
    fn write_checksums(&self, files: &[(String, String)]) -> Result<()> {
        let text: String = files
            .iter()
            .map(|(sha256, path)| format!("{sha256}  {path}\n"))
            .collect();
        atomic_file::write(&self.root.join("checksums.sha256"), |mut w| {
            w.write_all(text.as_bytes())?;
            Ok(w)
        })
    }

    pub fn read_checksums(&self) -> Result<Vec<(String, String)>> {
        let text = fs::read_to_string(self.root.join("checksums.sha256"))?;
        Ok(text
            .lines()
            .filter_map(|l| {
                l.split_once("  ")
                    .map(|(h, p)| (h.to_string(), p.to_string()))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic_file::small_disk::SmallDisk;
    use crate::test_support::device_info;

    pub(crate) fn info() -> DeviceInfo {
        device_info("Pixel 7 Pro/X")
    }

    /// Two phones of one model, backed up in the same second into one folder.
    #[test]
    fn two_backups_in_the_same_second_get_two_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let first = BackupDir::create(tmp.path(), &info(), 1_577_934_245, None).unwrap();
        let second = BackupDir::create(tmp.path(), &info(), 1_577_934_245, None).unwrap();
        assert_ne!(first.root(), second.root());
        let name = second
            .root()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(name.ends_with("-2"), "{name}");
    }

    /// Where a backup cannot go, the error names the place.
    #[test]
    fn a_place_for_backups_that_is_a_file_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-folder");
        std::fs::write(&file, b"x").unwrap();
        let Err(err) = BackupDir::create(&file, &info(), 1, None) else {
            panic!("a file is no place for a backup");
        };
        let text = err.to_string();
        assert!(text.contains(&file.display().to_string()), "{text}");
        assert!(text.contains("not a folder"), "{text}");
    }

    /// A damaged manifest is named, with or without a password.
    #[test]
    fn a_damaged_manifest_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let src = crate::test_support::source_phone();
        for pw in [None, Some("pw")] {
            let dest = tmp.path().join(pw.unwrap_or("plain"));
            let backup = crate::test_support::backup_of(&src, &dest, pw);
            let dir = BackupDir::open(&backup, pw.map(Password::new)).unwrap();
            let path = backup.join(dir.json_name("manifest.json"));
            let mut bytes = std::fs::read(&path).unwrap();
            let n = bytes.len();
            bytes[n - 20] ^= 1;
            std::fs::write(&path, bytes).unwrap();
            let text = dir.manifest().unwrap_err().to_string();
            assert!(text.contains(&path.display().to_string()), "{text}");
            assert!(text.contains("damaged"), "{text}");
        }
    }

    /// A backup without its manifest was stopped while it was made.
    #[test]
    fn an_interrupted_backup_says_so_when_read() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = BackupDir::create(tmp.path(), &info(), 1, None).unwrap();
        let text = dir.manifest().unwrap_err().to_string();
        assert!(text.contains(&dir.root().display().to_string()), "{text}");
        assert!(text.contains("interrupted before it finished"), "{text}");
    }

    #[test]
    fn creates_named_folder_with_header_and_readme() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1_577_934_245, None).unwrap();
        assert_eq!(
            d.root().file_name().unwrap(),
            "phonehop_20200102-030405Z_Pixel-7-Pro-X"
        );
        let h: Header =
            serde_json::from_slice(&std::fs::read(d.root().join("header.json")).unwrap()).unwrap();
        assert!(!h.encrypted);
        assert!(d.root().join("README.txt").is_file());
        let again = BackupDir::create(tmp.path(), &info(), 1_577_934_245, None).unwrap();
        assert_ne!(again.root(), d.root(), "never reuse a folder");
    }

    fn manifest_and_report() -> (Manifest, Report) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/backup-v0.1.0/plain");
        let old = BackupDir::open(&dir, None).unwrap();
        (old.manifest().unwrap(), old.report().unwrap())
    }

    /// A backup without a report was interrupted, so the report must wait for the list.
    #[test]
    fn without_a_checksum_list_there_is_no_report() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1, None).unwrap();
        std::fs::create_dir(d.root().join("checksums.sha256")).unwrap();
        let (manifest, report) = manifest_and_report();
        assert!(d.finish(&manifest, &report).is_err());
        assert!(!d.has_json("report.json"));
        assert_eq!(d.manifest().unwrap(), manifest);
    }

    /// Until the manifest has a checksum, a stop looks like damage.
    #[test]
    #[cfg(unix)] // on Windows, looking at a file can get in the way of its new name
    fn the_report_is_ready_before_the_manifest_gets_its_name() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1, Some(Password::new("pw"))).unwrap();
        let d = d.with_work_factor(15);
        let (manifest, report) = manifest_and_report();
        let named = d.sealed("report.json");
        let size = |path: &Path| fs::metadata(path).map_or(0, |m| m.len());
        std::thread::scope(|s| {
            let ready = s.spawn(|| {
                let start = std::time::Instant::now();
                while !d.has_json("manifest.json") {
                    assert!(start.elapsed().as_secs() < 60, "no manifest");
                    std::thread::yield_now();
                }
                size(&atomic_file::partial_path(&named)).max(size(&named))
            });
            d.finish(&manifest, &report).unwrap();
            assert_eq!(ready.join().unwrap(), size(&named));
        });
    }

    /// A restore needs the manifest only, so a report that does not fit must not cost it.
    #[test]
    fn a_report_that_does_not_fit_does_not_cost_the_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1, None).unwrap();
        let (manifest, mut report) = manifest_and_report();
        report.items[0].warnings = vec!["a file the phone could not read".into(); 2000];
        let _disk = SmallDisk::new(tmp.path(), 20_000);
        let err = d.finish(&manifest, &report).unwrap_err();
        assert!(err.ends_job(), "{err}");
        assert!(!d.has_json("report.json"));
        assert_eq!(d.manifest().unwrap(), manifest);
    }

    /// Moved out of its folder, a file is still for its owner only.
    #[cfg(unix)]
    #[test]
    fn the_files_of_a_backup_are_for_their_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1, None).unwrap();
        d.write_json("manifest.json", &1).unwrap();
        for name in ["header.json", "README.txt", "manifest.json"] {
            let meta = std::fs::metadata(d.root().join(name)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name}");
        }
    }

    /// Spec §7: a backup stays usable without phonehop, apps included.
    #[test]
    fn readme_tells_how_to_reinstall_apps_by_hand() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1_577_934_245, None).unwrap();
        let readme = std::fs::read_to_string(d.root().join("README.txt")).unwrap();
        for want in [
            "apps/<package name>/apk.0001.tar.zst",
            "apps/<number>/apk.0001.tar.zst.age",
            "age -d media/0001.0001.tar.zst.age",
            "The manifest says which folder each number is",
            "adb install-multiple *.apk",
            "what apps keep in Android/media",
            "only in encrypted backups",
        ] {
            assert!(readme.contains(want), "missing {want:?} in:\n{readme}");
        }
        assert!(readme.lines().all(|l| l.len() <= 80), "{readme}");
    }

    #[test]
    fn json_plain_and_encrypted() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1, None).unwrap();
        d.write_json("report.json", &vec![1, 2, 3]).unwrap();
        assert_eq!(
            d.read_json::<Vec<i32>>("report.json").unwrap(),
            vec![1, 2, 3]
        );

        let e = BackupDir::create(tmp.path(), &info(), 2, Some(Password::new("pw")))
            .unwrap()
            .with_work_factor(10);
        e.write_json("manifest.json", &"secret").unwrap();
        assert!(e.root().join("manifest.json.age").is_file());
        assert!(!e.root().join("manifest.json").exists());
        let reopened = BackupDir::open(e.root(), Some(Password::new("pw"))).unwrap();
        assert_eq!(
            reopened.read_json::<String>("manifest.json").unwrap(),
            "secret"
        );
        let no_pw = BackupDir::open(e.root(), None).unwrap();
        assert!(matches!(
            no_pw.read_json::<String>("manifest.json"),
            Err(Error::Usage(_))
        ));
        let bad = BackupDir::open(e.root(), Some(Password::new("nope"))).unwrap();
        assert!(matches!(
            bad.read_json::<String>("manifest.json"),
            Err(Error::WrongPassword)
        ));
    }

    #[test]
    fn open_rejects_newer_format() {
        let tmp = tempfile::tempdir().unwrap();
        let d = BackupDir::create(tmp.path(), &info(), 1, None).unwrap();
        let mut h = d.header().clone();
        h.version = 9;
        std::fs::write(
            d.root().join("header.json"),
            serde_json::to_vec(&h).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            BackupDir::open(d.root(), None),
            Err(Error::Format(_))
        ));
    }
}
