//! A restore that was cut short, run again: only what the phone's tar was writing is
//! phonehop's to finish; every other file is the user's (spec §8.5).

use std::path::Path;

use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::run_backup;
use crate::engine::run_restore;
use crate::fake_phone::{FakeDevice, PARTIAL_MTIME};
use crate::format::BackupDir;
use crate::journal::{Change, Journal};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Report;
use crate::test_support::{app_phone, backup_of, camera_phone, job, restore_job};

/// An hour after the restore stopped.
const LATER: u64 = PARTIAL_MTIME + 3_600;

/// Folders DCIM and DCIM/Camera, then whole 20,000-byte files.
fn after_files(n: usize) -> usize {
    2 * 512 + n * (512 + 20_480)
}

fn camera(name: &str) -> String {
    format!("{R}/DCIM/Camera/{name}")
}

fn three_videos(root: &Path) -> std::path::PathBuf {
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000), ("c.mp4", 20_000)]);
    backup_of(&src, root, None)
}

fn restore(target: &FakeDevice, backup: &Path) -> Report {
    run_restore(restore_job(target, backup, None), &mut |_: &Event| {}).unwrap()
}

fn kept_warning(report: &Report, name: &str) -> bool {
    let warnings = &report.items[0].warnings;
    warnings
        .iter()
        .any(|w| w.contains(&format!("kept the phone's own DCIM/Camera/{name}")))
}

/// The restore stopped in c.mp4 or right before it. A week later the user has changed
/// a.mp4, which had arrived whole: smaller, as long, longer.
#[test]
fn a_file_that_arrived_whole_and_was_changed_since_is_kept_by_the_next_run() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    for cut in [after_files(2) + 512 + 8_000, after_files(2)] {
        for mine in [&b"my notes"[..], &[9; 20_000], &[9; 30_000]] {
            let target = FakeDevice::android(34).with_serial(&format!("S{cut}{}", mine.len()));
            target.cut_next_restore_after(cut);
            target.stay_gone();
            assert_eq!(restore(&target, &backup).exit_code(), 1);
            target.come_back();
            target.put_file(&camera("a.mp4"), mine, LATER);
            let report = restore(&target, &backup);
            assert_eq!(report.exit_code(), 0, "{report:?}");
            assert!(target.file(&camera("a.mp4")) == Some((mine.to_vec(), LATER)));
            assert!(kept_warning(&report, "a.mp4"), "{report:?}");
            let c = target.file(&camera("c.mp4")).unwrap();
            assert!(c == (vec![2; 20_000], 1_600_000_002), "{cut}");
        }
    }
}

/// The phone was lost in b.mp4. While phonehop waited, the user changed a.mp4.
#[test]
fn a_file_changed_while_phonehop_waits_is_kept_by_the_next_try() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(after_files(1) + 512 + 8_000);
    let mut changed = false;
    let report = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) && !changed {
            changed = true;
            target.put_file(&camera("a.mp4"), b"nineteen bytes, mine", LATER);
        }
    })
    .unwrap();
    assert!(changed);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let a = target.file(&camera("a.mp4")).unwrap();
    assert_eq!(a, (b"nineteen bytes, mine".to_vec(), LATER));
    assert!(kept_warning(&report, "a.mp4"), "{report:?}");
    for (i, name) in ["b.mp4", "c.mp4"].iter().enumerate() {
        let f = target.file(&camera(name)).unwrap();
        assert!(f == (vec![i as u8 + 1; 20_000], 1_600_000_001 + i as u64));
    }
}

/// The last file that went out arrived whole; the phone was lost before tar ended. Then the
/// user changed that file.
#[test]
fn the_last_file_sent_whole_and_changed_since_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(after_files(2));
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    assert!(target.file(&camera("b.mp4")) == Some((vec![1; 20_000], 1_600_000_001)));
    target.come_back();
    target.put_file(&camera("b.mp4"), b"my edit", LATER);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        target.file(&camera("b.mp4")),
        Some((b"my edit".to_vec(), LATER))
    );
    assert!(kept_warning(&report, "b.mp4"), "{report:?}");
}

/// The first run was cut in a.mp4. The second one finished a.mp4, lost the phone in
/// b.mp4, and while it waited the user changed a.mp4: the change stays.
#[test]
fn a_file_finished_for_an_earlier_run_and_changed_since_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(2 * 512 + 512 + 8_000);
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    target.come_back();
    target.cut_next_restore_after(after_files(1) + 512 + 8_000);
    let mut changed = false;
    let report = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) && !changed {
            changed = true;
            target.put_file(&camera("a.mp4"), b"mine", LATER);
        }
    })
    .unwrap();
    assert!(changed);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        target.file(&camera("a.mp4")),
        Some((b"mine".to_vec(), LATER))
    );
    assert!(kept_warning(&report, "a.mp4"), "{report:?}");
}

/// phonehop 0.2 logged every file it sent, nothing else. Of those, only the last one the
/// phone has can be cut short.
#[test]
fn a_log_of_phonehop_0_2_finishes_only_its_last_file() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    target.put_file(&camera("a.mp4"), b"my notes", 1_700_000_000);
    target.put_file(&camera("b.mp4"), &[1; 8_000], 1_700_000_000);
    let manifest = BackupDir::open(&backup, None).unwrap().manifest().unwrap();
    let journal = Journal::new(backup.parent().unwrap().join(".state"));
    let id = format!("{}|{}", manifest.created_at, manifest.source.serial);
    std::fs::create_dir_all(journal.dir()).unwrap();
    std::fs::write(
        journal.log_path("restore-1.log"),
        "\"DCIM/Camera/a.mp4\"\n\"DCIM/Camera/b.mp4\"\n",
    )
    .unwrap();
    let change = Change::RestoreFiles {
        backup: id,
        log: "restore-1.log".into(),
    };
    journal.record(&target.info().serial, change).unwrap();
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let a = target.file(&camera("a.mp4")).unwrap();
    assert_eq!(a, (b"my notes".to_vec(), 1_700_000_000));
    let b = target.file(&camera("b.mp4")).unwrap();
    assert!(b == (vec![1; 20_000], 1_600_000_001));
    assert!(journal.pending(&target.info().serial).unwrap().is_empty());
}

/// Three runs lost the phone while an app was installed: none of them sent a photo, so
/// none leaves a file to finish, nor a notice that says so on every later run.
#[test]
fn a_restore_that_sent_no_file_leaves_nothing_to_finish() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Apps, CategoryId::Photos]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = FakeDevice::android(35).with_serial("NEW01");
    for _ in 0..3 {
        target.disconnect_next_stream(1);
        target.stay_gone();
        let report = restore(&target, &backup);
        assert!(report.stopped.is_some(), "{report:?}");
        target.come_back();
    }
    let journal = Journal::new(backup.parent().unwrap().join(".state"));
    let files = journal.pending("NEW01").unwrap().into_iter();
    let left: Vec<_> = files
        .filter(|e| matches!(e.change, Change::RestoreFiles { .. }))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// phonehop's own folder cannot be written to once the restore has begun (a full disk, a
/// permission): the restore still ends with a report, and Wi-Fi and the rest still run.
#[cfg(unix)]
#[test]
fn a_state_folder_that_fails_during_the_restore_still_gives_a_report() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let state = backup.parent().unwrap().join(".state");
    let target = FakeDevice::android(34);
    let mut locked = false;
    let result = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { .. }) && !locked {
            locked = true;
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
    });
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let report = result.unwrap();
    assert!(locked);
    assert_eq!(report.exit_code(), 2, "{report:?}");
    assert!(
        !target.exists(&camera("a.mp4")),
        "nothing goes out without its log"
    );
}

/// The first run was cut in b.mp4. The user deleted a.mp4, and the second run sent a.mp4
/// and b.mp4 again, but adb lost what came after part of a.mp4. b.mp4 is still the first
/// run's cut file, untouched by the second: a.mp4 is the one the second run cut.
#[test]
fn a_file_the_second_run_never_reached_does_not_hide_its_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(after_files(1) + 512 + 8_000);
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    target.come_back();
    let rm = crate::device::cmd::Cmd::new("rm").args(["-rf", &camera("a.mp4")]);
    assert_eq!(target.run(&rm).unwrap().code, 0);
    target.lose_next_restore_after(2 * 512 + 512 + 8_000);
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    target.come_back();
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    for (i, name) in ["a.mp4", "b.mp4"].iter().enumerate() {
        let f = target.file(&camera(name)).unwrap();
        assert!(
            f == (vec![i as u8; 20_000], 1_600_000_000 + i as u64),
            "{name}"
        );
    }
}

/// A damaged report says nothing about what the backup holds: the restore goes on.
#[test]
fn a_backup_with_a_damaged_report_is_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&camera_phone(&[("a.mp4", 3_000)]), tmp.path(), Some("pw"));
    let report_file = backup.join("report.json.age");
    let mut bytes = std::fs::read(&report_file).unwrap();
    let n = bytes.len();
    bytes[n - 20] ^= 1;
    std::fs::write(&report_file, bytes).unwrap();
    let target = FakeDevice::android(34);
    let mut notes = Vec::new();
    let report = run_restore(
        restore_job(&target, &backup, Some("pw")),
        &mut |e: &Event| {
            if let Event::Notice { message } = e {
                notes.push(message.clone());
            }
        },
    )
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(target.exists(&camera("a.mp4")));
    assert!(
        notes
            .iter()
            .any(|n| n.contains("report") && n.contains("damaged")),
        "{notes:?}"
    );
}

/// phonehop's own folder cannot be written once the photos are on the phone: the report
/// says so in a notice.
#[cfg(unix)]
#[test]
fn notes_that_cannot_be_tidied_up_are_a_notice() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let state = backup.parent().unwrap().join(".state");
    let target = FakeDevice::android(34);
    let mut notes = Vec::new();
    let result = run_restore(
        restore_job(&target, &backup, None),
        &mut |e: &Event| match e {
            Event::ItemFinished { report } if report.item == "photos:DCIM" => {
                std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
            }
            Event::Notice { message } => notes.push(message.clone()),
            _ => {}
        },
    );
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let report = result.unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(
        notes.iter().any(|n| n.contains("could not tidy up")),
        "{notes:?}"
    );
}

/// Photos and files: two folders, so that one can finish while the other is cut.
fn photos_and_files(root: &Path) -> std::path::PathBuf {
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
    src.put_file(&format!("{R}/Download/d.pdf"), &[5; 20_000], 1);
    backup_of(&src, root, None)
}

/// The first try broke in b.mp4. The second one got nowhere, though adb had taken more:
/// b.mp4 is still this job's to finish, and the job finishes it.
#[test]
fn a_file_cut_short_is_finished_when_the_next_try_gets_nowhere() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(after_files(1) + 512 + 8_000);
    target.lose_next_restore_after(100);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(report.items[0].warnings.is_empty(), "{report:?}");
    let b = target.file(&camera("b.mp4")).unwrap();
    assert!(b == (vec![1; 20_000], 1_600_000_001));
}

/// The photos arrived whole, the files were cut. Later the user put an older version of
/// b.mp4 back: it is the user's, not something the restore cut short.
#[test]
fn a_folder_that_arrived_whole_leaves_nothing_cut_short() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = photos_and_files(tmp.path());
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(usize::MAX);
    target.cut_next_restore_after(2 * 512 + 8_000);
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    target.come_back();
    target.put_file(&camera("b.mp4"), b"an older version", 1_500_000_000);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let b = target.file(&camera("b.mp4")).unwrap();
    assert_eq!(b, (b"an older version".to_vec(), 1_500_000_000));
    let d = target.file(&format!("{R}/Download/d.pdf")).unwrap();
    assert!(d == (vec![5; 20_000], 1));
}

/// phonehop 0.2 left b.mp4 cut short. The next run finished it, and stopped in another
/// folder. Then the user changed b.mp4: the old log's word about it no longer counts.
#[test]
fn a_file_a_later_run_finished_is_not_claimed_by_an_older_log() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = photos_and_files(tmp.path());
    let target = FakeDevice::android(34);
    target.put_file(&camera("a.mp4"), &[0; 20_000], 1_600_000_000);
    target.put_file(&camera("b.mp4"), &[1; 8_000], PARTIAL_MTIME);
    let manifest = BackupDir::open(&backup, None).unwrap().manifest().unwrap();
    let journal = Journal::new(backup.parent().unwrap().join(".state"));
    std::fs::create_dir_all(journal.dir()).unwrap();
    std::fs::write(
        journal.log_path("restore-1.log"),
        "\"DCIM/Camera/a.mp4\"\n\"DCIM/Camera/b.mp4\"\n",
    )
    .unwrap();
    let change = Change::RestoreFiles {
        backup: format!("{}|{}", manifest.created_at, manifest.source.serial),
        log: "restore-1.log".into(),
    };
    journal.record(&target.info().serial, change).unwrap();
    // The second run finishes b.mp4 and is cut in the files.
    target.cut_next_restore_after(usize::MAX);
    target.cut_next_restore_after(2 * 512 + 8_000);
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    assert!(target.file(&camera("b.mp4")) == Some((vec![1; 20_000], 1_600_000_001)));
    target.come_back();
    target.put_file(&camera("b.mp4"), b"my edit", LATER);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        target.file(&camera("b.mp4")),
        Some((b"my edit".to_vec(), LATER))
    );
}

/// The first run was cut in b.mp4. The second one sent b.mp4 again, but none of it arrived
/// before adb lost the phone: b.mp4 is still the first run's cut file, and the second run
/// finishes it.
#[test]
fn an_earlier_runs_cut_file_that_a_try_did_not_reach_is_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(after_files(1) + 512 + 8_000);
    target.stay_gone();
    assert_eq!(restore(&target, &backup).exit_code(), 1);
    target.come_back();
    target.lose_next_restore_after(100);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(report.items[0].warnings.is_empty(), "{report:?}");
    let b = target.file(&camera("b.mp4")).unwrap();
    assert!(b == (vec![1; 20_000], 1_600_000_001));
}

/// DCIM/Camera/a.mp4 is empty on the phone after the restore wrote it, and the job then
/// stops: in another folder, or because the phone is full. The next run repairs a.mp4, as
/// the report promised.
#[test]
fn a_file_found_broken_is_repaired_by_the_next_run_also_when_the_job_stopped() {
    for full in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
        src.put_file(&format!("{R}/Pictures/p.jpg"), &[7; 20_000], 1);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        // Not an empty phone: the room is then judged file by file.
        target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
        target.empty_after_restore(&camera("a.mp4"));
        let mut first = restore_job(&target, &backup, None);
        if full {
            // a.mp4 fits, b.mp4 does not.
            target.set_free_kb(25);
            first.space_reserve = 0;
        } else {
            target.cut_next_restore_after(usize::MAX);
            target.cut_next_restore_after(2 * 512 + 8_000);
            target.stay_gone();
        }
        let report = run_restore(first, &mut |_: &Event| {}).unwrap();
        assert!(report.stopped.is_some(), "{report:?}");
        assert_eq!(target.file(&camera("a.mp4")).unwrap().0.len(), 0, "{full}");
        target.come_back();
        target.set_free_kb(50_000_000);
        let report = restore(&target, &backup);
        assert_eq!(report.exit_code(), 0, "{full}: {report:?}");
        let a = target.file(&camera("a.mp4")).unwrap();
        assert!(a == (vec![0; 20_000], 1_600_000_000), "{full}");
    }
}

/// A file vanishes from the phone while phonehop looks whether everything arrived: what
/// arrived is still there, and the folder is done.
#[test]
fn a_file_that_vanishes_while_it_is_listed_does_not_fail_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    let thumb = format!("{R}/DCIM/Camera/.thumb.jpg");
    target.put_file(&thumb, b"t", 1);
    let mut armed = false;
    let report = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { .. }) && !armed {
            armed = true;
            target.vanishes_while_listed(&thumb);
        }
    })
    .unwrap();
    assert!(armed);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(!target.exists(&thumb), "the fault did happen");
}

/// A phone just set up gets the right time while apps are installed: its clock jumps ahead.
/// The photos are then cut short. The file being written is dated by the new clock, and the
/// next run still finishes it.
#[test]
fn a_phone_clock_that_jumps_ahead_does_not_hide_a_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    let mut jumped = false;
    target.cut_next_restore_after(after_files(1) + 512 + 8_000);
    target.stay_gone();
    let first = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { .. }) && !jumped {
            jumped = true;
            target.clock_jumps_ahead(86_400);
        }
    })
    .unwrap();
    assert_eq!(first.exit_code(), 1);
    target.come_back();
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let b = target.file(&camera("b.mp4")).unwrap();
    assert!(b == (vec![1; 20_000], 1_600_000_001));
}

/// The stream broke right after a.mp4. While phonehop waited, the user put an older version
/// of a.mp4 there: it is theirs.
#[test]
fn an_older_version_put_back_during_a_wait_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = three_videos(tmp.path());
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(after_files(1));
    let mut put = false;
    let report = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) && !put {
            put = true;
            target.put_file(&camera("a.mp4"), b"my older version", 1_500_000_000);
        }
    })
    .unwrap();
    assert!(put);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        target.file(&camera("a.mp4")).unwrap().0,
        b"my older version".to_vec()
    );
}

/// The gallery refresh leaves a.mp4 empty, and another folder failed in the same run: the
/// next run repairs a.mp4.
#[test]
fn a_file_the_gallery_refresh_broke_is_repaired_also_when_another_folder_failed() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("a.mp4", 20_000)]);
    src.put_file(&format!("{R}/Pictures/p.jpg"), &[7; 20_000], 1);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.empty_at_gallery_refresh(&camera("a.mp4"));
    target.cut_next_restore_after(usize::MAX);
    // tar gives up in the pictures; the phone stays.
    target.end_next_restore_after(2 * 512 + 8_000, 2);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 2, "{report:?}");
    assert_eq!(target.file(&camera("a.mp4")).unwrap().0.len(), 0);
    let report = restore(&target, &backup);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let a = target.file(&camera("a.mp4")).unwrap();
    assert!(a == (vec![0; 20_000], 1_600_000_000));
}

/// a.mp4 has the backup's date but no bytes, and the stream then broke, so its size was
/// never checked: the next try, and the next run, finish it.
#[test]
fn a_file_with_the_backups_date_but_too_few_bytes_is_finished() {
    for in_the_wait in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = three_videos(tmp.path());
        let target = FakeDevice::android(34);
        let empty = || target.put_file(&camera("a.mp4"), b"", 1_600_000_000);
        target.cut_next_restore_after(after_files(1) + 1_024);
        let report = if in_the_wait {
            let mut done = false;
            run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
                if matches!(e, Event::Waiting { .. }) && !done {
                    done = true;
                    empty();
                }
            })
            .unwrap()
        } else {
            target.stay_gone();
            restore(&target, &backup);
            target.come_back();
            empty();
            restore(&target, &backup)
        };
        assert_eq!(report.exit_code(), 0, "{in_the_wait}: {report:?}");
        let a = target.file(&camera("a.mp4")).unwrap();
        assert!(a == (vec![0; 20_000], 1_600_000_000), "{in_the_wait}");
    }
}

/// tar gave up in DCIM's b.mp4, the phone stayed. Then the pictures were all on the phone
/// already, so their stream sent nothing, and the phone's clock had jumped a day ahead. That
/// empty stream says nothing about DCIM's: b.mp4 is finished by the next run, and a version
/// the user put there an hour later is theirs.
#[test]
fn a_stream_that_sent_nothing_does_not_speak_for_the_one_before() {
    for users_own in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
        let p = format!("{R}/Pictures/p.jpg");
        src.put_file(&p, &[7; 3_000], 1);
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        target.put_file(&p, &[7; 3_000], 1);
        target.end_next_restore_after(after_files(1) + 512 + 8_000, 2);
        let mut jumped = false;
        let first = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
            if let Event::ItemStarted { item, .. } = e {
                if item == "photos:Pictures" && !jumped {
                    jumped = true;
                    target.clock_jumps_ahead(86_400);
                }
            }
        })
        .unwrap();
        assert!(jumped);
        assert_eq!(first.exit_code(), 2, "{first:?}");
        if users_own {
            target.put_file(&camera("b.mp4"), b"mine", PARTIAL_MTIME + 3_600);
        }
        let report = restore(&target, &backup);
        assert_eq!(report.exit_code(), 0, "{users_own}: {report:?}");
        let b = target.file(&camera("b.mp4")).unwrap();
        if users_own {
            assert_eq!(b, (b"mine".to_vec(), PARTIAL_MTIME + 3_600));
        } else {
            assert!(b == (vec![1; 20_000], 1_600_000_001));
        }
    }
}
