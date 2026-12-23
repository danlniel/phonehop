use serde::Serialize;

use super::backup_dir::BackupDir;
use super::manifest::PartInfo;
use super::safe_path::safe_rel_path;
use crate::checksum::sha256_file;
use crate::format::part_reader::{open_part, verify_checksum};
use crate::format::safe_path::part_file;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome, Report};
use crate::{Error, Result};

/// A category with chosen items that are not in the backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gap {
    pub category: CategoryId,
    pub not_done: usize,
    /// Items of this category the backup had to do.
    pub total: usize,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyReport {
    pub parts_checked: u64,
    pub entries_checked: u64,
    pub damaged: Vec<String>,
    pub missing: Vec<String>,
    /// Files that could not be checked: an encrypted manifest or report, without the password,
    /// in a backup of phonehop 0.2.0 or older, which has no checksum for them.
    pub unchecked: Vec<String>,
    pub deep: bool,
    /// Whether the backup finished with every chosen item done; `None` when that could not be
    /// read (no password given, or a damaged report).
    pub complete: Option<bool>,
    /// The report is written last: without it the backup was interrupted.
    pub has_report: bool,
    /// Why the backup stopped early.
    pub stopped: Option<String>,
    pub not_done: Vec<ItemReport>,
    pub gaps: Vec<Gap>,
    /// What it lacks without the user's doing (`Manifest::notes`).
    pub notes: Vec<String>,
    /// Items that were backed up with warnings, e.g. files the phone could not read.
    pub with_warnings: Vec<ItemReport>,
}

impl VerifyReport {
    /// Every file the backup lists is there and undamaged.
    pub fn intact(&self) -> bool {
        self.damaged.is_empty() && self.missing.is_empty()
    }

    /// Intact, and known to be complete.
    pub fn ok(&self) -> bool {
        self.intact() && self.complete == Some(true)
    }

    /// 0: OK. 1: damaged. 2: intact, but incomplete or not known to be complete.
    pub fn exit_code(&self) -> i32 {
        if self.ok() {
            0
        } else if self.intact() {
            2
        } else {
            1
        }
    }

    /// A JSON file's content, or `None` when it is absent (the caller says what that means) or
    /// damaged. `password_ok`: the password opened another file of this backup, so if it does
    /// not open this one, this one is damaged. So is one with a wrong checksum.
    fn take<T>(
        &mut self,
        dir: &BackupDir,
        name: &str,
        read: Option<Result<T>>,
        password_ok: bool,
    ) -> Result<Option<T>> {
        let name = dir.json_name(name);
        let known = self.damaged.contains(&name);
        match read {
            None => Ok(None),
            Some(Ok(v)) => Ok(Some(v)),
            Some(Err(_)) if known => Ok(None),
            Some(Err(e)) if is_damage(&e) || (password_ok && matches!(e, Error::WrongPassword)) => {
                self.damaged.push(name);
                Ok(None)
            }
            Some(Err(e)) => Err(e),
        }
    }

    fn read_outcome(&mut self, report: Report) {
        self.not_done = report.not_done().cloned().collect();
        for c in CategoryId::ALL {
            let of = |i: &&ItemReport| i.category == c;
            let not_done = self.not_done.iter().filter(of).count();
            if not_done > 0 {
                let done = report
                    .items
                    .iter()
                    .filter(of)
                    .filter(|i| matches!(i.outcome, Outcome::Done { .. }))
                    .count();
                self.gaps.push(Gap {
                    category: c,
                    not_done,
                    total: not_done + done,
                });
            }
        }
        self.complete = Some(report.stopped.is_none() && self.not_done.is_empty());
        self.stopped = report.stopped;
        self.with_warnings = report
            .items
            .into_iter()
            .filter(|i| matches!(i.outcome, Outcome::Done { .. }) && !i.warnings.is_empty())
            .collect();
    }
}

/// The file's contents are wrong, as opposed to the computer failing to read it.
fn is_damage(e: &Error) -> bool {
    use std::io::ErrorKind::{InvalidData, UnexpectedEof};
    match e {
        Error::Json(_) | Error::Format(_) | Error::File { .. } => true,
        Error::Io(io) => matches!(io.kind(), InvalidData | UnexpectedEof),
        _ => false,
    }
}

pub fn verify(dir: &BackupDir) -> Result<VerifyReport> {
    let mut r = VerifyReport {
        deep: !dir.header().encrypted || dir.password().is_some(),
        ..VerifyReport::default()
    };
    let checksums = match dir.read_checksums() {
        Ok(l) => Some(l),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            r.missing.push("checksums.sha256".into());
            None
        }
        Err(e) if is_damage(&e) => {
            r.damaged.push("checksums.sha256".into());
            None
        }
        Err(e) => return Err(e),
    };
    let has_checksums = checksums.is_some();
    let listed = checksums.unwrap_or_default();
    let ends = ["manifest.json", "report.json"].map(|name| dir.json_name(name));
    // One that is not there is dealt with below: without a report the backup was interrupted.
    for name in ends.iter().filter(|name| dir.root().join(name).is_file()) {
        match listed.iter().find(|(_, path)| path == name) {
            Some((sha, _)) if &sha256_file(&dir.root().join(name))? != sha => {
                r.damaged.push(name.clone());
            }
            None if !r.deep => r.unchecked.push(name.clone()),
            _ => {}
        }
    }
    r.has_report = dir.has_json("report.json");
    let has_manifest = dir.has_json("manifest.json");
    let report = (r.deep && r.has_report).then(|| dir.report());
    let manifest = (r.deep && has_manifest).then(|| dir.manifest());
    let password_ok = matches!(report, Some(Ok(_))) || matches!(manifest, Some(Ok(_)));
    if let Some(report) = r.take(dir, "report.json", report, password_ok)? {
        r.read_outcome(report);
    } else if !r.has_report {
        r.complete = Some(false);
    }
    let manifest = r.take(dir, "manifest.json", manifest, password_ok)?;
    if !has_manifest {
        r.missing.push(dir.json_name("manifest.json"));
    }
    for (sha, path) in listed.iter().filter(|(_, path)| !ends.contains(path)) {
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
    let Some(manifest) = manifest else {
        return Ok(r);
    };
    r.notes = manifest.notes().into_iter().map(str::to_string).collect();
    for part in &manifest.parts {
        let absent = if has_checksums {
            !listed.iter().any(|(_, p)| p == &part.path)
        } else {
            // Checked against the manifest alone.
            r.parts_checked += 1;
            part_file(dir.root(), &part.path).is_ok_and(|f| !f.is_file())
        };
        if absent && !r.missing.contains(&part.path) {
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
    use crate::format::Password;
    use crate::format::manifest::{BackupOptions, Manifest};
    use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
    use crate::format::tar_entry::{EntryKind, EntryMeta};
    use crate::model::category::CategoryId;
    use crate::test_support::device_info;

    fn item(name: &str, outcome: Outcome) -> ItemReport {
        ItemReport {
            item: name.into(),
            category: CategoryId::from_id(name.split(':').next().unwrap()).unwrap(),
            outcome,
            warnings: vec![],
        }
    }

    fn done() -> Outcome {
        Outcome::Done { detail: "x".into() }
    }

    fn skipped(reason: &str) -> Outcome {
        Outcome::Skipped {
            reason: reason.into(),
        }
    }

    fn report(items: Vec<ItemReport>) -> Report {
        Report {
            job: "backup".into(),
            device: "d".into(),
            started_at: "a".into(),
            finished_at: "b".into(),
            stopped: None,
            items,
        }
    }

    /// 0.2.0 and older copied no app media and did not say so.
    #[test]
    fn a_backup_of_an_older_phonehop_lacks_app_media() {
        let (_tmp, d) = make(None);
        let r = verify(&d).unwrap();
        assert!(r.ok(), "what it has is whole");
        assert_eq!(r.notes, [crate::format::manifest::NO_APP_MEDIA]);
    }

    fn make(pw: Option<&str>) -> (tempfile::TempDir, BackupDir) {
        let tmp = tempfile::tempdir().unwrap();
        let info = device_info("M");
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
        d.finish(&m, &report(vec![item("photos:DCIM", done())]))
            .unwrap();
        (tmp, d)
    }

    #[test]
    fn clean_backup_verifies_deeply() {
        let (_t, d) = make(None);
        let r = verify(&d).unwrap();
        assert!(r.ok() && r.deep);
        assert_eq!((r.parts_checked, r.entries_checked), (1, 1));
        let text = std::fs::read_to_string(d.root().join("checksums.sha256")).unwrap();
        let names: Vec<&str> = text.lines().map(|l| &l[66..]).collect();
        assert_eq!(
            names,
            ["media/DCIM.0001.tar.zst", "manifest.json", "report.json"]
        );
    }

    #[test]
    fn encrypted_without_password_checks_checksums_only() {
        let (_t, d) = make(Some("pw"));
        let shallow = BackupDir::open(d.root(), None).unwrap();
        let r = verify(&shallow).unwrap();
        assert!(r.intact() && !r.ok() && !r.deep);
        assert_eq!((r.complete, r.exit_code()), (None, 2));
        let deep = BackupDir::open(d.root(), Some(Password::new("pw"))).unwrap();
        assert!(verify(&deep).unwrap().deep);
    }

    /// A locked category is skipped in every backup of a phone without root.
    #[test]
    fn items_skipped_on_purpose_do_not_make_a_backup_incomplete() {
        let (_t, d) = make(None);
        let r = report(vec![
            item("photos:DCIM", done()),
            item("files:Download", skipped("left out by the exclude rules")),
            item("appdata", skipped("Needs a rooted phone")),
        ]);
        d.finish(&d.manifest().unwrap(), &r).unwrap();
        assert!(verify(&d).unwrap().ok());
    }

    #[test]
    fn gaps_count_the_items_not_done_per_category() {
        let (_t, d) = make(None);
        let mut r = report(vec![
            item("photos:DCIM", done()),
            item("apps:com.a.a", done()),
            item("apps:com.a.b", Outcome::Failed { error: "x".into() }),
            item("apps:com.a.c", skipped("the job stopped before this item")),
            item("wifi", skipped("Needs a rooted phone")),
        ]);
        r.stopped = Some("gone".into());
        d.finish(&d.manifest().unwrap(), &r).unwrap();
        let v = verify(&d).unwrap();
        assert_eq!(
            v.gaps,
            vec![Gap {
                category: CategoryId::Apps,
                not_done: 2,
                total: 3
            }]
        );
        assert_eq!(v.not_done.len(), 2);
        assert_eq!((v.complete, v.exit_code()), (Some(false), 2));
    }

    #[test]
    fn a_damaged_report_is_damage() {
        for pw in [None, Some("pw")] {
            let (_t, d) = make(pw);
            let p = d.root().join(d.json_name("report.json"));
            let len = std::fs::metadata(&p).unwrap().len();
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_len(len - 5).unwrap();
            let r = verify(&d).unwrap();
            assert_eq!(r.damaged, vec![d.json_name("report.json")], "{r:?}");
            assert_eq!((r.complete, r.exit_code()), (None, 1));
        }
    }

    #[test]
    fn a_damaged_manifest_is_damage() {
        for pw in [None, Some("pw")] {
            let (_t, d) = make(pw);
            let p = d.root().join(d.json_name("manifest.json"));
            let len = std::fs::metadata(&p).unwrap().len();
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_len(len - 5).unwrap();
            let r = verify(&d).unwrap();
            assert_eq!(r.damaged, vec![d.json_name("manifest.json")], "{r:?}");
            assert_eq!((r.parts_checked, r.exit_code()), (1, 1));
        }
    }

    /// Damage in an age header looks like a wrong password; the other file tells them apart.
    #[test]
    fn a_file_the_right_password_does_not_open_is_damage() {
        for name in ["report.json", "manifest.json"] {
            let (_t, d) = make(Some("pw"));
            let other = BackupDir::open(d.root(), Some(Password::new("nope")))
                .unwrap()
                .with_work_factor(10);
            other.write_json(name, &"x").unwrap();
            let r = verify(&d).unwrap();
            assert_eq!(r.damaged, vec![d.json_name(name)], "{r:?}");
            assert_eq!(r.exit_code(), 1);
        }
    }

    #[test]
    fn without_checksums_the_parts_are_checked_against_the_manifest() {
        let (_t, d) = make(None);
        std::fs::remove_file(d.root().join("checksums.sha256")).unwrap();
        let r = verify(&d).unwrap();
        assert_eq!(r.missing, vec!["checksums.sha256"]);
        assert_eq!((r.damaged.len(), r.entries_checked), (0, 1));
        std::fs::remove_file(d.root().join("media/DCIM.0001.tar.zst")).unwrap();
        let r = verify(&d).unwrap();
        assert_eq!(
            r.missing,
            vec!["checksums.sha256", "media/DCIM.0001.tar.zst"]
        );
    }

    /// The start of an encrypted file is damaged, and no other file can tell whether the
    /// password is right. The checksum can.
    #[test]
    fn a_damaged_manifest_is_not_a_wrong_password() {
        let (_t, d) = make(Some("pw"));
        let path = d.root().join("manifest.json.age");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[40] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        std::fs::remove_file(d.root().join("report.json.age")).unwrap();
        let r = verify(&d).unwrap();
        assert_eq!(
            (r.damaged, r.has_report),
            (vec!["manifest.json.age".to_string()], false)
        );
    }

    #[test]
    fn a_checksum_list_that_is_not_text_is_damage() {
        let (_t, d) = make(None);
        std::fs::write(d.root().join("checksums.sha256"), [0xff, 0xfe, 0x00]).unwrap();
        let r = verify(&d).unwrap();
        assert_eq!(
            (r.damaged.as_slice(), r.exit_code()),
            (&["checksums.sha256".to_string()][..], 1)
        );
        assert_eq!(
            r.entries_checked, 1,
            "the parts are checked against the manifest"
        );
    }

    #[test]
    fn a_wrong_password_is_an_error_not_damage() {
        let (_t, d) = make(Some("pw"));
        let bad = BackupDir::open(d.root(), Some(Password::new("nope"))).unwrap();
        assert!(matches!(verify(&bad), Err(Error::WrongPassword)));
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
        d.finish(&m, &d.report().unwrap()).unwrap();
        // The list has the wrong checksum now too, so put the part's real one back.
        let list = d.root().join("checksums.sha256");
        let real = sha256_file(&d.root().join("media/DCIM.0001.tar.zst")).unwrap();
        let text = std::fs::read_to_string(&list).unwrap();
        std::fs::write(&list, text.replace(&"0".repeat(64), &real)).unwrap();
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

    /// Without a list of checksums nothing warns before the manifest is read: a damaged one
    /// is damage, not an error of the check.
    #[test]
    fn a_damaged_manifest_without_checksums_is_damage() {
        let tmp = tempfile::tempdir().unwrap();
        let backup =
            crate::test_support::backup_of(&crate::test_support::source_phone(), tmp.path(), None);
        std::fs::remove_file(backup.join("checksums.sha256")).unwrap();
        let manifest = backup.join("manifest.json");
        let mut bytes = std::fs::read(&manifest).unwrap();
        let n = bytes.len();
        bytes[n - 20] ^= 1;
        std::fs::write(&manifest, bytes).unwrap();
        let r = verify(&BackupDir::open(&backup, None).unwrap()).unwrap();
        assert!(r.damaged.contains(&"manifest.json".to_string()), "{r:?}");
    }
}
