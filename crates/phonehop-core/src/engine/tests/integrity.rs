//! Damage to a backup shows, also without its password.

use std::path::Path;

use crate::checksum::sha256_file;
use crate::format::verify::{VerifyReport, verify};
use crate::format::{BackupDir, Password};
use crate::test_support::{backup_of, source_phone};

fn flip_a_bit(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(path, bytes).unwrap();
}

fn check(backup: &Path, password: Option<&str>) -> VerifyReport {
    verify(&BackupDir::open(backup, password.map(Password::new)).unwrap()).unwrap()
}

/// Without a manifest that can be read, nothing can be restored: `sha256sum -c` and `verify`
/// must not call such a backup intact.
#[test]
fn a_damaged_manifest_or_report_shows_without_the_password() {
    for name in ["manifest.json.age", "report.json.age"] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), Some("pw"));
        assert_eq!(check(&backup, None).exit_code(), 2);
        flip_a_bit(&backup.join(name));
        for password in [None, Some("pw")] {
            let r = check(&backup, password);
            assert_eq!(
                (r.damaged.as_slice(), r.exit_code()),
                (&[name.to_string()][..], 1)
            );
        }
    }
}

#[test]
fn the_checksum_list_has_every_part_the_manifest_and_the_report() {
    for (password, end) in [(None, ""), (Some("pw"), ".age")] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), password);
        let dir = BackupDir::open(&backup, password.map(Password::new)).unwrap();
        let listed = dir.read_checksums().unwrap();
        let mut expected: Vec<String> = dir
            .manifest()
            .unwrap()
            .parts
            .into_iter()
            .map(|p| p.path)
            .collect();
        expected.extend([format!("manifest.json{end}"), format!("report.json{end}")]);
        let names: Vec<&String> = listed.iter().map(|(_, path)| path).collect();
        assert_eq!(names, expected.iter().collect::<Vec<_>>());
        for (sha, path) in &listed {
            assert_eq!(sha, &sha256_file(&backup.join(path)).unwrap(), "{path}");
        }
        // They are not parts.
        assert_eq!(check(&backup, password).parts_checked, 2);
    }
}

/// The report gets its name last. A backup that was killed just before that was interrupted;
/// none of its files is lost.
#[test]
fn a_listed_report_that_is_not_there_means_interrupted_not_damaged() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    std::fs::remove_file(backup.join("report.json")).unwrap();
    assert!(
        std::fs::read_to_string(backup.join("checksums.sha256"))
            .unwrap()
            .contains("report.json")
    );
    let r = check(&backup, None);
    assert!(r.intact() && !r.has_report, "{r:?}");
    assert_eq!((r.complete, r.exit_code()), (Some(false), 2));
}
