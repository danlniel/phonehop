use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::crypto::{Password, decrypt_reader, encrypt_writer};
use super::header::Header;
use super::manifest::PartInfo;
use super::part::PartSpec;
use crate::model::category::CategoryId;
use crate::model::phone::DeviceInfo;
use crate::time::utc_stamp;
use crate::{Error, Result};

pub const README_TXT: &str = "\
This folder is a phonehop backup of an Android phone.

Restore it with:   phonehop restore \"<this folder>\"

Without phonehop: every part is a standard tar archive compressed with zstd,
and encrypted with age (passphrase) when its name ends in .age:

  age -d media/DCIM.0001.tar.zst.age | zstd -d | tar -x     (encrypted)
  zstd -d < media/DCIM.0001.tar.zst | tar -x                 (not encrypted)

Apps: apps/<package name>/apk.0001.tar.zst holds an app's base.apk and split
APKs (encrypted backups: apps/<number>/apk.0001.tar.zst.age, and the manifest
says which app each number is). Unpack them into an empty folder and install
them together with:   adb install-multiple *.apk
App data, Wi-Fi networks and device IDs are only in encrypted backups.

Check integrity without the password:   sha256sum -c checksums.sha256

header.json says whether the backup is encrypted. manifest.json(.age) lists
everything inside. report.json(.age) says what was backed up, skipped or failed.
";

pub struct BackupDir {
    root: PathBuf,
    header: Header,
    password: Option<Password>,
    work_factor: Option<u8>,
}

fn write_atomic(
    path: &Path,
    write: impl FnOnce(BufWriter<File>) -> Result<BufWriter<File>>,
) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".partial");
    let tmp = PathBuf::from(tmp);
    let out = write(BufWriter::new(File::create(&tmp)?))?;
    let f = out.into_inner().map_err(|e| e.into_error())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    Ok(())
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

    pub fn create(
        parent: &Path,
        info: &DeviceInfo,
        now: u64,
        password: Option<Password>,
    ) -> Result<Self> {
        fs::create_dir_all(parent)?;
        let root = parent.join(Self::folder_name(info, now));
        fs::create_dir(&root)?;
        let header = Header::new(password.is_some());
        let json = serde_json::to_vec_pretty(&header)?;
        write_atomic(&root.join("header.json"), |mut w| {
            w.write_all(&json)?;
            Ok(w)
        })?;
        fs::write(root.join("README.txt"), README_TXT)?;
        Ok(BackupDir {
            root,
            header,
            password,
            work_factor: None,
        })
    }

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

    pub fn write_json<T: Serialize>(&self, name: &str, v: &T) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(v)?;
        let path = self.sealed(name);
        if self.header.encrypted {
            let pw = self.need_password()?.clone();
            let wf = self.work_factor;
            write_atomic(&path, |out| {
                let mut w = encrypt_writer(out, &pw, wf)?;
                w.write_all(&bytes)?;
                Ok(w.finish()?)
            })
        } else {
            write_atomic(&path, |mut out| {
                out.write_all(&bytes)?;
                Ok(out)
            })
        }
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

    pub fn write_checksums(&self, parts: &[PartInfo]) -> Result<()> {
        let text: String = parts
            .iter()
            .map(|p| format!("{}  {}\n", p.sha256, p.path))
            .collect();
        write_atomic(&self.root.join("checksums.sha256"), |mut w| {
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
    use crate::model::phone::RootMode;

    pub(crate) fn info() -> DeviceInfo {
        DeviceInfo {
            serial: "S".into(),
            model: "Pixel 7 Pro/X".into(),
            manufacturer: "Google".into(),
            android_release: "14".into(),
            sdk: 34,
            abi: "arm64-v8a".into(),
            root: RootMode::None,
        }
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
        assert!(
            BackupDir::create(tmp.path(), &info(), 1_577_934_245, None).is_err(),
            "never reuse a folder"
        );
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
            "adb install-multiple *.apk",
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
