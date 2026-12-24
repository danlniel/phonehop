//! Backups to a computer whose disk fills up, or cannot hold a large file.

use std::path::Path;

use crate::Error;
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

/// FAT32 refuses files over 4 GiB. Whether that shows while the file is written or when its
/// part is closed, the file is named, and the other folders are backed up.
#[test]
fn a_file_too_large_for_the_drive_is_named_and_the_other_folders_go_on() {
    use std::io::ErrorKind::{FileTooLarge, StorageFull};
    for (size, answer) in [
        (300_000, FileTooLarge),
        (10_100, FileTooLarge),
        (300_000, StorageFull),
        (10_100, StorageFull),
    ] {
        let dev = FakeDevice::android(34);
        dev.put_file(&format!("{R}/DCIM/a.jpg"), &noise(3000), 1);
        dev.put_file(&format!("{R}/DCIM/big.mp4"), &noise(size), 1);
        dev.put_file(&format!("{R}/Download/doc.pdf"), &noise(3000), 1);
        let tmp = tempfile::tempdir().unwrap();
        let mut job = job(&dev, tmp.path());
        job.split_bytes = 5000;
        job.space_reserve = 0;
        let disk = SmallDisk::with_largest_file(tmp.path(), 10_000, answer);
        let (dir, report) = run_backup(job, &mut |_: &Event| {}).unwrap();
        drop(disk);
        assert_eq!((report.stopped.as_ref(), report.exit_code()), (None, 2));
        let photos = report.items.iter().find(|i| i.item == "photos:DCIM");
        let Outcome::Failed { error } = &photos.unwrap().outcome else {
            panic!("{photos:?}");
        };
        assert!(
            error.starts_with("DCIM/big.mp4: ") && error.contains("4 GB"),
            "{error}"
        );
        assert!(is_done(&report, "files:Download"));
        assert_eq!(partial_files(&dir), Vec::<String>::new());
        assert!(!dir.join("media/DCIM.0001.tar.zst").exists());
    }
}

/// Tar fails then, too, because nobody reads on. That says nothing about the phone.
#[test]
fn a_full_disk_is_not_blamed_on_the_phone() {
    let dev = FakeDevice::android(34);
    dev.put_file(&format!("{R}/DCIM/big.mp4"), &noise(3_000_000), 1);
    dev.set_tar_exit(1);
    let tmp = tempfile::tempdir().unwrap();
    let job = job(&dev, tmp.path());
    let disk = SmallDisk::new(tmp.path(), job.space_reserve + 500_000);
    let (_, report) = run_backup(job, &mut |_: &Event| {}).unwrap();
    drop(disk);
    let stopped = report.stopped.unwrap();
    assert!(stopped.contains("no storage space"), "{stopped}");
    let log = dev.log();
    let looks = log.iter().filter(|c| c.contains("get-started-user-state"));
    assert_eq!(looks.count(), 1, "only at the start: {log:?}");
}

/// The disk filled up in the middle of a folder: the phone's stream is given up on at once,
/// not read to its end (adb would read all of it, spec §14 S20).
#[test]
fn a_full_disk_abandons_the_phones_stream() {
    let dev = FakeDevice::android(34);
    dev.put_file(&format!("{R}/DCIM/big.mp4"), &noise(3_000_000), 1);
    let tmp = tempfile::tempdir().unwrap();
    let job = job(&dev, tmp.path());
    let disk = SmallDisk::new(tmp.path(), job.space_reserve + 500_000);
    let (_, report) = run_backup(job, &mut |_: &Event| {}).unwrap();
    drop(disk);
    assert!(report.stopped.is_some(), "{report:?}");
    let abandoned = dev.abandoned();
    assert_eq!(abandoned.len(), 1, "{abandoned:?}");
    assert!(abandoned[0].starts_with("tar -c"), "{abandoned:?}");
    assert!(abandoned[0].contains("DCIM"), "{abandoned:?}");
}

/// A backup that goes through ends every stream as usual.
#[test]
fn a_backup_abandons_no_stream() {
    let dev = phone();
    let tmp = tempfile::tempdir().unwrap();
    let (_, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(dev.abandoned(), Vec::<String>::new());
}

#[test]
fn the_room_for_the_last_files_counts_as_needed() {
    let dev = phone();
    let tmp = tempfile::tempdir().unwrap();
    let mut job = job(&dev, tmp.path());
    assert_eq!(job.space_reserve, 64 * 1024);
    job.free_space = |_| Ok(100_000); // enough for the 40 000 bytes of files alone
    let result = run_backup(job, &mut |_: &Event| {});
    assert!(matches!(result, Err(Error::NoSpace { .. })), "{result:?}");
}
