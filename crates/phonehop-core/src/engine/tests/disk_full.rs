//! Backups to a computer whose disk fills up.

use std::path::Path;

use crate::atomic_file::noise;
use crate::atomic_file::small_disk::{SmallDisk, used};
use crate::device::STORAGE_ROOT as R;
use crate::engine::run_backup;
use crate::fake_phone::FakeDevice;
use crate::format::BackupDir;
use crate::format::verify::verify;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::job;

/// Two folders of small files: their bytes only reach the disk when a part is closed.
fn phone() -> FakeDevice {
    let d = FakeDevice::android(34);
    for (i, bytes) in noise(40_000).chunks(5000).enumerate() {
        let folder = if i < 4 { "DCIM" } else { "Download" };
        d.put_file(&format!("{R}/{folder}/{i}.bin"), bytes, 1);
    }
    d
}

fn partial_files(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(folder).unwrap() {
        let path = e.unwrap().path();
        if path.is_dir() {
            found.extend(partial_files(&path));
        } else if path.extension().is_some_and(|x| x == "partial") {
            found.push(path.display().to_string());
        }
    }
    found
}

fn is_done(report: &Report, item: &str) -> bool {
    let of = |i: &&crate::model::report::ItemReport| i.item == item;
    let found = report.items.iter().find(of).unwrap();
    matches!(found.outcome, Outcome::Done { .. })
}

/// Wherever the disk fills up, what was finished before stays a backup that can be read.
#[test]
fn a_full_disk_never_costs_the_folders_that_were_done() {
    let dev = phone();
    let whole = tempfile::tempdir().unwrap();
    let (dir, _) = run_backup(job(&dev, whole.path()), &mut |_: &Event| {}).unwrap();
    let needed = used(&dir);
    let mut stopped_after_the_photos = 0;
    for missing in (0..20).map(|i| 200 + i * 1200) {
        let tmp = tempfile::tempdir().unwrap();
        let job = job(&dev, tmp.path());
        let disk = SmallDisk::new(tmp.path(), needed + job.space_reserve - missing);
        let (dir, report) = run_backup(job, &mut |_: &Event| {})
            .unwrap_or_else(|e| panic!("{missing} bytes short: {e}"));
        drop(disk);
        assert_eq!(partial_files(&dir), Vec::<String>::new());
        let checked = verify(&BackupDir::open(&dir, None).unwrap()).unwrap();
        assert!(checked.intact(), "{missing} bytes short: {checked:?}");
        if report.stopped.is_none() {
            assert_eq!(checked.exit_code(), 0);
            continue;
        }
        assert_eq!((report.exit_code(), checked.exit_code()), (1, 2));
        assert!(!is_done(&report, "files:Download"));
        let photos = is_done(&report, "photos:DCIM");
        stopped_after_the_photos += u32::from(photos);
        let kept = dir.join("media/DCIM.0001.tar.zst").is_file();
        assert_eq!(kept, photos, "{missing} bytes short");
        assert_eq!(checked.entries_checked > 0, photos);
    }
    assert!(stopped_after_the_photos > 5, "{stopped_after_the_photos}");
}
