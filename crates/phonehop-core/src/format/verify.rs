use serde::Serialize;

use super::backup_dir::BackupDir;
use super::manifest::{Manifest, PartInfo};
use super::part::{open_part, part_file, sha256_file, verify_checksum};
use super::safety::safe_rel_path;
use crate::{Error, Result};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub parts_checked: u64,
    pub entries_checked: u64,
    pub damaged: Vec<String>,
    pub missing: Vec<String>,
    pub deep: bool,
}

impl VerifyReport {
    pub fn ok(&self) -> bool {
        self.damaged.is_empty() && self.missing.is_empty()
    }
}

pub fn verify(dir: &BackupDir) -> Result<VerifyReport> {
    let mut r = VerifyReport::default();
    let listed = dir.read_checksums()?;
    for (sha, path) in &listed {
        r.parts_checked += 1;
        let Ok(full) = part_file(dir.root(), path) else {
            r.damaged.push(path.clone()); // points outside the backup: never read
            continue;
        };
        if !full.is_file() {
            r.missing.push(path.clone());
        } else if &sha256_file(&full)? != sha {
            r.damaged.push(path.clone());
        }
    }
    r.deep = !dir.header().encrypted || dir.password().is_some();
    if !r.deep {
        return Ok(r);
    }
    let manifest: Manifest = dir.read_json("manifest.json")?;
    for part in &manifest.parts {
        if !listed.iter().any(|(_, p)| p == &part.path) && !r.missing.contains(&part.path) {
            r.missing.push(part.path.clone());
        }
        if r.missing.contains(&part.path) || r.damaged.contains(&part.path) {
            continue;
        }
        // The same check restore makes: against the manifest (authenticated when encrypted).
        match verify_checksum(dir.root(), part) {
            Ok(()) => {}
            Err(Error::Checksum(_) | Error::UnsafePath(_)) => r.damaged.push(part.path.clone()),
            Err(e) => return Err(e),
        }
    }
    let good: Vec<&PartInfo> = manifest
        .parts
        .iter()
        .filter(|p| !r.missing.contains(&p.path) && !r.damaged.contains(&p.path))
        .collect();
    for part in good {
        let mut ar = open_part(dir.root(), part, dir.password())?;
        for entry in ar.entries()? {
            let mut e = entry?;
            safe_rel_path(&e.path()?.to_string_lossy())?;
            std::io::copy(&mut e, &mut std::io::sink())?;
            r.entries_checked += 1;
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::CategoryId;
    use crate::cmd::RootMode;
    use crate::device::DeviceInfo;
    use crate::format::Password;
    use crate::format::manifest::{BackupOptions, Manifest};
    use crate::format::part::{DEFAULT_SPLIT_BYTES, EntryKind, EntryMeta, PartSeriesWriter};

    fn make(pw: Option<&str>) -> (tempfile::TempDir, BackupDir) {
        let tmp = tempfile::tempdir().unwrap();
        let info = DeviceInfo {
            serial: "S".into(),
            model: "M".into(),
            manufacturer: "X".into(),
            android_release: "14".into(),
            sdk: 34,
            abi: "arm64-v8a".into(),
            root: RootMode::None,
        };
        let d = BackupDir::create(tmp.path(), &info, 1, pw.map(Password::new))
            .unwrap()
            .with_work_factor(10);
        let mut w = PartSeriesWriter::new(d.part_spec(
            "media/DCIM",
            CategoryId::Photos,
            3,
            DEFAULT_SPLIT_BYTES,
        ));
        let meta = EntryMeta {
            path: "DCIM/a.jpg".into(),
            mtime: 1,
            mode: 0o660,
            kind: EntryKind::File { size: 3 },
        };
        w.append(&meta, &mut b"abc".as_slice()).unwrap();
        let parts = w.finish().unwrap();
        d.write_checksums(&parts).unwrap();
        let m = Manifest {
            format_version: 1,
            created_at: "x".into(),
            tool_version: "0.1.0".into(),
            source: info,
            categories: vec![],
            parts,
            options: BackupOptions {
                compression_level: 3,
                excludes: vec![],
            },
            apps: vec![],
        };
        d.write_json("manifest.json", &m).unwrap();
        (tmp, d)
    }

    #[test]
    fn clean_backup_verifies_deeply() {
        let (_t, d) = make(None);
        let r = verify(&d).unwrap();
        assert!(r.ok() && r.deep);
        assert_eq!((r.parts_checked, r.entries_checked), (1, 1));
        let text = std::fs::read_to_string(d.root().join("checksums.sha256")).unwrap();
        assert!(text.ends_with("  media/DCIM.0001.tar.zst\n"));
    }

    #[test]
    fn encrypted_without_password_checks_checksums_only() {
        let (_t, d) = make(Some("pw"));
        let shallow = BackupDir::open(d.root(), None).unwrap();
        let r = verify(&shallow).unwrap();
        assert!(r.ok() && !r.deep);
        let deep = BackupDir::open(d.root(), Some(Password::new("pw"))).unwrap();
        assert!(verify(&deep).unwrap().deep);
    }

    #[test]
    fn a_listed_path_outside_the_backup_is_not_read() {
        let (t, d) = make(None);
        // A file next to the backup folder, listed with its correct checksum.
        let outside = t.path().join("outside.bin");
        std::fs::write(&outside, b"secret").unwrap();
        let sha = sha256_file(&outside).unwrap();
        let list = d.root().join("checksums.sha256");
        let mut text = std::fs::read_to_string(&list).unwrap();
        text.push_str(&format!(
            "{sha}  ../outside.bin\n{sha}  {}\n",
            outside.display()
        ));
        std::fs::write(&list, text).unwrap();
        let r = verify(&d).unwrap();
        assert_eq!(r.damaged.len(), 2, "{r:?}");
    }

    #[test]
    fn deep_verify_compares_the_manifest_checksums() {
        let (_t, d) = make(None);
        let mut m: Manifest = d.read_json("manifest.json").unwrap();
        m.parts[0].sha256 = "0".repeat(64);
        d.write_json("manifest.json", &m).unwrap();
        assert_eq!(verify(&d).unwrap().damaged, vec!["media/DCIM.0001.tar.zst"]);
    }

    #[test]
    fn reports_damaged_and_missing() {
        let (_t, d) = make(None);
        let p = d.root().join("media/DCIM.0001.tar.zst");
        let mut b = std::fs::read(&p).unwrap();
        b[0] ^= 1;
        std::fs::write(&p, &b).unwrap();
        assert_eq!(verify(&d).unwrap().damaged, vec!["media/DCIM.0001.tar.zst"]);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(verify(&d).unwrap().missing, vec!["media/DCIM.0001.tar.zst"]);
    }
}
