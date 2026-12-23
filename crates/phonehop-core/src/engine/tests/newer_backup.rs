//! Backups from a newer phonehop, with categories and reasons this one does not know.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::checksum::{sha256, sha256_file};
use crate::engine::run_restore;
use crate::fake_phone::FakeDevice;
use crate::format::BackupDir;
use crate::format::verify::verify;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::test_support::{backup_of, restore_job, source_phone};

/// Changes a JSON file of a plain backup, and its checksum.
pub(super) fn edit(backup: &Path, name: &str, change: impl FnOnce(&mut Value)) {
    let path = backup.join(name);
    let before = std::fs::read(&path).unwrap();
    let mut value = serde_json::from_slice(&before).unwrap();
    change(&mut value);
    let after = serde_json::to_vec(&value).unwrap();
    std::fs::write(&path, &after).unwrap();
    let list = backup.join("checksums.sha256");
    let sums = std::fs::read_to_string(&list).unwrap();
    std::fs::write(&list, sums.replace(&sha256(&before), &sha256(&after))).unwrap();
}

/// A backup with one more category, whose part looks like the others.
fn newer_backup(dir: &Path) -> PathBuf {
    let backup = backup_of(&source_phone(), dir, None);
    let part = "holograms.0001.tar.zst";
    std::fs::copy(backup.join("media/DCIM.0001.tar.zst"), backup.join(part)).unwrap();
    let sum = sha256_file(&backup.join(part)).unwrap();
    let list = backup.join("checksums.sha256");
    let sums = std::fs::read_to_string(&list).unwrap();
    std::fs::write(&list, format!("{sums}{sum}  {part}\n")).unwrap();
    edit(&backup, "manifest.json", |m| {
        m["categories"].as_array_mut().unwrap().extend([
            json!({"category": "holograms", "included": true}),
            json!({"category": "smells", "included": false, "newer_reason": "needs_a_nose"}),
        ]);
        let mut p = m["parts"][0].clone();
        p["path"] = part.into();
        p["series"] = "holograms".into();
        p["category"] = "holograms".into();
        m["parts"].as_array_mut().unwrap().push(p);
    });
    edit(&backup, "report.json", |r| {
        r["items"].as_array_mut().unwrap().push(
            json!({"item": "holograms", "category": "holograms", "outcome": "done", "detail": "1"}),
        );
    });
    backup
}

#[test]
fn what_this_phonehop_knows_is_restored_and_the_rest_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = newer_backup(tmp.path());
    let target = FakeDevice::android(34).with_serial("NEW01");
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let outcome = |name: &str| {
        let found = report.items.iter().find(|i| i.item == name);
        &found
            .unwrap_or_else(|| panic!("{name} in {report:?}"))
            .outcome
    };
    assert!(matches!(outcome("photos:DCIM"), Outcome::Done { .. }));
    assert!(matches!(outcome("files:Download"), Outcome::Done { .. }));
    assert!(
        matches!(outcome("holograms"), Outcome::Skipped { reason } if reason.contains("newer phonehop"))
    );
}

#[test]
fn verify_checks_the_parts_of_a_category_it_does_not_know() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = newer_backup(tmp.path());
    let dir = BackupDir::open(&backup, None).unwrap();
    let r = verify(&dir).unwrap();
    assert!(r.ok(), "{r:?}");
    assert_eq!(r.parts_checked, 3);
    std::fs::write(backup.join("holograms.0001.tar.zst"), b"x").unwrap();
    assert_eq!(verify(&dir).unwrap().damaged, ["holograms.0001.tar.zst"]);
}

/// A known series never belongs to an unknown category: such a backup was edited.
#[test]
fn photos_under_an_unknown_category_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = newer_backup(tmp.path());
    edit(&backup, "manifest.json", |m| {
        m["parts"][0]["category"] = "holograms".into();
    });
    let target = FakeDevice::android(34).with_serial("NEW01");
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let photos = report
        .items
        .iter()
        .find(|i| i.item == "media/DCIM")
        .unwrap();
    assert!(
        matches!(&photos.outcome, Outcome::Failed { error } if error.contains("wrong category"))
    );
    assert_eq!(CategoryId::from_id("holograms"), None);
}
