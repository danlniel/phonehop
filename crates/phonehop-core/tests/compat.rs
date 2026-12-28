//! Backups made by phonehop 0.1.0 must keep working (spec §7, compatibility).
#![cfg(feature = "fake")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use phonehop_core::device::STORAGE_ROOT as R;
use phonehop_core::engine::{
    BackupJob, Event, ExportJob, RestoreJob, run_backup, run_export, run_restore,
};
use phonehop_core::fake_phone::FakeDevice;
use phonehop_core::format::verify::verify;
use phonehop_core::format::{BackupDir, Manifest, Password};

const PASSWORD: &str = "compat-v010";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/backup-v0.1.0")
}

fn phone() -> FakeDevice {
    let d = FakeDevice::android(34);
    d.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
    d.put_file(
        &format!("{R}/Download/doc.pdf"),
        &[7u8; 3000],
        1_600_000_001,
    );
    d
}

/// Run once, on the 0.1.0 code (main at c37a46e), before any 1b change:
/// `cargo test -p phonehop-core --features fake --test compat -- --ignored make_v010_fixtures`
#[test]
#[ignore]
fn make_v010_fixtures() {
    assert_eq!(
        phonehop_core::VERSION,
        "0.1.0",
        "fixtures must come from 0.1.0"
    );
    let out = fixtures();
    assert!(
        !out.exists(),
        "{} exists: never regenerate it",
        out.display()
    );
    // Same file system as `out`, so the finished folders can be renamed into place.
    let work = out.with_file_name(".v010-work");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&out).unwrap();
    for (name, pw) in [("plain", None), ("encrypted", Some(PASSWORD))] {
        let dev = phone();
        let mut j = BackupJob::new(&dev, work.join(name));
        j.free_space = |_| Ok(u64::MAX);
        j.now = 1_766_300_000;
        j.password = pw.map(Password::new);
        j.work_factor = Some(10);
        let (dir, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0);
        // `phonehop_*/` is gitignored, and the folder name does not matter to a reader.
        std::fs::rename(&dir, out.join(name)).unwrap();
    }
    std::fs::remove_dir_all(&work).unwrap();
}

fn open(name: &str, pw: Option<&str>) -> BackupDir {
    BackupDir::open(&fixtures().join(name), pw.map(Password::new)).unwrap()
}

#[test]
fn v010_backups_verify() {
    let r = verify(&open("plain", None)).unwrap();
    assert!(r.ok() && r.deep && r.entries_checked > 0, "{r:?}");
    let r = verify(&open("encrypted", Some(PASSWORD))).unwrap();
    assert!(r.ok() && r.deep, "{r:?}");
    let r = verify(&open("encrypted", None)).unwrap();
    assert!(r.intact() && !r.deep && r.complete.is_none(), "{r:?}");
    // 0.1.0 wrote no checksum for these two.
    assert_eq!(r.unchecked, ["manifest.json.age", "report.json.age"]);
    for (name, pw) in [("plain", None), ("encrypted", Some(PASSWORD))] {
        let r = verify(&open(name, pw)).unwrap();
        assert_eq!(r.unchecked, Vec::<String>::new());
    }
}

#[test]
fn v010_manifest_reads() {
    let m: Manifest = open("plain", None).read_json("manifest.json").unwrap();
    assert_eq!(m.tool_version, "0.1.0");
    assert_eq!(m.contents().len(), 2);
    assert_eq!(m.parts.len(), 2);
}

#[test]
fn v010_backups_restore() {
    for (name, pw) in [("plain", None), ("encrypted", Some(PASSWORD))] {
        let target = FakeDevice::android(36).with_serial("COMPAT");
        let state = tempfile::tempdir().unwrap();
        let mut j = RestoreJob::new(&target, fixtures().join(name));
        j.password = pw.map(Password::new);
        j.reconnect_timeout = Duration::from_millis(10);
        j.journal = phonehop_core::journal::Journal::new(state.path());
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{name}: {report:?}");
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/a.jpg")),
            Some((b"jpeg-a".to_vec(), 1_600_000_000))
        );
        assert_eq!(
            target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
            vec![7u8; 3000]
        );
    }
}

#[test]
fn v010_backups_can_be_exported() {
    for (name, pw) in [("plain", None), ("encrypted", Some(PASSWORD))] {
        let tmp = tempfile::tempdir().unwrap();
        let mut j = ExportJob::new(fixtures().join(name), tmp.path().join("out"));
        j.password = pw.map(Password::new);
        let (dir, report) = run_export(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let pdf = std::fs::read(dir.join("Files/Download/doc.pdf")).unwrap();
        assert_eq!(pdf, [7u8; 3000]);
        // 13 September 2020, 12:26 UTC: September everywhere.
        let photo = dir.join("Photos/DCIM/Camera/2020-09/a.jpg");
        assert_eq!(std::fs::read(photo).unwrap(), b"jpeg-a");
    }
}
