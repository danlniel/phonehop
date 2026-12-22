//! Pulled cables, stopped jobs, and what the next run finishes.

use crate::Error;
use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::Manifest;
use crate::journal::Change;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{
    CHAT, app_phone, apps_restore, backup_of, camera_phone, confirmed, full_backup, job,
    restore_job, rooted_target, source_phone,
};

#[test]
fn one_disconnect_is_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.disconnect_next_stream(1);
    let mut waited = false;
    let (dir, report) = run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            waited = true;
        }
    })
    .unwrap();
    assert!(waited);
    assert_eq!(report.exit_code(), 0);
    let m: Manifest = crate::format::BackupDir::open(&dir, None)
        .unwrap()
        .read_json("manifest.json")
        .unwrap();
    assert_eq!(
        m.parts.len(),
        2,
        "the aborted first attempt left no extra parts"
    );
}

#[test]
fn a_second_disconnect_stops_the_job_with_a_report() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.disconnect_next_stream(2);
    let (_dir, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert!(report.stopped.is_some());
    assert_eq!(report.exit_code(), 1);
    let item = |n: &str| report.items.iter().find(|i| i.item == n).unwrap();
    assert!(matches!(
        item("photos:DCIM").outcome,
        Outcome::Failed { .. }
    ));
    assert!(matches!(
        item("files:Download").outcome,
        Outcome::Skipped { .. }
    ));
}

#[test]
fn restore_retries_once_after_disconnect() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.disconnect_next_stream(1);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0);
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
}

#[test]
fn a_file_cut_off_by_a_disconnect_is_restored_whole_on_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FakeDevice::android(34);
    let video = vec![5u8; 20_000];
    src.put_file(&format!("{R}/DCIM/Camera/v.mp4"), &video, 1_600_000_000);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    // Headers of DCIM, DCIM/Camera and v.mp4, then 8000 of its 20000 bytes.
    target.cut_next_restore_after(3 * 512 + 8_000);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let (data, mtime) = target.file(&format!("{R}/DCIM/Camera/v.mp4")).unwrap();
    assert_eq!((data.len(), mtime), (video.len(), 1_600_000_000));
    assert!(data == video);
}

#[test]
fn every_file_a_broken_stream_may_have_cut_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    // First try breaks inside b.mp4; the retry breaks earlier, inside a.mp4.
    target.cut_next_restore_after(3 * 512 + 20_480 + 512 + 8_000);
    target.cut_next_restore_after(3 * 512 + 8_000);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 1);
    let w = &report.items[0].warnings;
    for f in ["DCIM/Camera/a.mp4", "DCIM/Camera/b.mp4"] {
        assert!(w.iter().any(|x| x.contains(f)), "{f}: {w:?}");
    }
}

#[test]
fn a_file_in_flight_when_the_phone_is_lost_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("v.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(3 * 512 + 8_000);
    target.stay_gone();
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 1);
    let photos = &report.items[0];
    assert!(
        photos
            .warnings
            .iter()
            .any(|w| w.contains("DCIM/Camera/v.mp4") && w.contains("delete it")),
        "{photos:?}"
    );
}

#[test]
fn a_restore_cut_short_is_finished_by_the_next_run() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("v.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(3 * 512 + 8_000);
    target.stay_gone();
    let first = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(first.exit_code(), 1);
    assert!(
        target
            .file(&format!("{R}/DCIM/Camera/v.mp4"))
            .unwrap()
            .0
            .len()
            < 20_000
    );

    target.come_back();
    let mut notes = Vec::new();
    let second = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notes.push(message.clone());
        }
    })
    .unwrap();
    assert_eq!(second.exit_code(), 0, "{second:?}");
    assert_eq!(
        target
            .file(&format!("{R}/DCIM/Camera/v.mp4"))
            .unwrap()
            .0
            .len(),
        20_000
    );
    assert!(notes.iter().any(|n| n.contains("cut short")), "{notes:?}");
    let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
    assert!(j.pending(&target.info().serial).unwrap().is_empty());
    let logs = std::fs::read_dir(j.dir()).unwrap().filter(|e| {
        e.as_ref()
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".log")
    });
    assert_eq!(logs.count(), 0, "finished logs are deleted");
}

#[test]
fn a_series_that_failed_mid_stream_is_finished_by_the_next_run() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("v.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    // tar on the phone gives up inside v.mp4 and exits with an error; the phone stays.
    target.cut_next_restore_after(3 * 512 + 8_000);
    target.fail_next_restore_exit(2);
    let first = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(first.exit_code(), 2, "{first:?}");
    assert!(
        target
            .file(&format!("{R}/DCIM/Camera/v.mp4"))
            .unwrap()
            .0
            .len()
            < 20_000
    );
    let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
    assert_eq!(
        j.pending(&target.info().serial).unwrap().len(),
        1,
        "kept for the next run"
    );

    let second = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(second.exit_code(), 0, "{second:?}");
    assert_eq!(
        target
            .file(&format!("{R}/DCIM/Camera/v.mp4"))
            .unwrap()
            .0
            .len(),
        20_000
    );
    assert!(j.pending(&target.info().serial).unwrap().is_empty());
}

#[test]
fn a_series_that_failed_before_sending_leaves_nothing_to_finish() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let part = backup.join("media/Download.0001.tar.zst");
    let mut b = std::fs::read(&part).unwrap();
    b[0] ^= 1;
    std::fs::write(&part, b).unwrap();
    let target = FakeDevice::android(34);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 2, "{report:?}");
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
    assert!(j.pending(&target.info().serial).unwrap().is_empty());
}

#[test]
fn a_restore_that_cannot_start_leaves_nothing_to_finish() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let full = FakeDevice::android(34);
    full.set_free_kb(1);
    assert!(matches!(
        run_restore(restore_job(&full, &backup, None), &mut |_: &Event| {}),
        Err(Error::NoSpace { .. })
    ));
    let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
    assert!(j.pending(&full.info().serial).unwrap().is_empty());
}

#[test]
fn jobs_undo_what_an_earlier_run_left_first() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.set_setting("global", "verifier_verify_adb_installs", "0");
    let j = crate::journal::Journal::new(tmp.path().join(".state"));
    j.record(
        &dev.info().serial,
        crate::journal::Change::Setting {
            namespace: "global".into(),
            key: "verifier_verify_adb_installs".into(),
            old: Some("1".into()),
        },
    )
    .unwrap();
    let mut notes = 0;
    run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
        if matches!(e, Event::Notice { .. }) {
            notes += 1;
        }
    })
    .unwrap();
    assert_eq!(notes, 1);
    assert_eq!(
        dev.setting("global", "verifier_verify_adb_installs")
            .as_deref(),
        Some("1")
    );
}

#[test]
fn a_disconnect_during_an_apk_is_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    dev.disconnect_next_stream(1);
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Apps]);
    let mut waited = 0;
    let (_, report) = run_backup(j, &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            waited += 1;
        }
    })
    .unwrap();
    assert_eq!((report.exit_code(), waited), (0, 1), "{report:?}");
}

#[test]
fn a_retried_install_leaves_no_session_behind() {
    for cut_at_commit in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(35).with_serial("NEW01");
        if cut_at_commit {
            target.disconnect_on("pm install-commit 101", 1);
        } else {
            target.disconnect_next_stream(1);
        }
        let j = apps_restore(tmp.path(), &target);
        let journal = j.journal.clone();
        let mut waited = 0;
        let report = run_restore(j, &mut |e: &Event| {
            waited += usize::from(matches!(e, Event::Waiting { .. }));
        })
        .unwrap();
        assert_eq!((report.exit_code(), waited), (0, 1), "{report:?}");
        assert!(target.app(CHAT).is_some());
        assert_eq!(target.open_sessions(), 0);
        assert_eq!(journal.pending("NEW01").unwrap(), vec![]);
        let notes = crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(notes, Vec::<String>::new());
    }
}

#[test]
fn a_session_of_a_phone_that_stays_away_is_kept_for_the_next_run() {
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(35).with_serial("NEW01");
    target.disconnect_next_stream(1);
    target.stay_gone();
    let j = apps_restore(tmp.path(), &target);
    let journal = j.journal.clone();
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_ne!(report.exit_code(), 0);
    assert_eq!(journal.pending("NEW01").unwrap().len(), 1);
    target.come_back();
    assert_eq!(
        crate::journal::recover(&target, &journal).unwrap(),
        vec!["An earlier run was interrupted: cancelled an unfinished app install."]
    );
    assert_eq!(target.open_sessions(), 0);
}

#[test]
fn a_second_job_on_the_same_phone_is_refused_before_any_command() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    let job_of_restore = confirmed(&target, &backup);
    let journal = job_of_restore.journal.clone();
    let _held = journal.lock_phone("NEW01").unwrap().unwrap();
    journal.record("NEW01", Change::FrameworkStopped).unwrap();
    let before = target.log().len();
    let err = run_restore(job_of_restore, &mut |_: &Event| {}).unwrap_err();
    assert!(
        err.to_string()
            .contains("another phonehop is working on this phone"),
        "{err}"
    );
    let mut b = job(&target, tmp.path());
    b.journal = journal.clone();
    let err = run_backup(b, &mut |_: &Event| {}).unwrap_err();
    assert!(
        err.to_string()
            .contains("another phonehop is working on this phone"),
        "{err}"
    );
    assert_eq!(target.log().len(), before, "{:?}", target.log());
    assert_eq!(journal.pending("NEW01").unwrap().len(), 1);
}

#[test]
fn a_damaged_journal_stops_a_job_before_any_command() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    let restore = confirmed(&target, &backup);
    let path = restore.journal.dir().join("journal.json");
    std::fs::create_dir_all(restore.journal.dir()).unwrap();
    std::fs::write(&path, "[{").unwrap();
    let mut b = job(&target, tmp.path());
    b.journal = restore.journal.clone();
    let before = target.log().len();
    for err in [
        run_restore(restore, &mut |_: &Event| {}).unwrap_err(),
        run_backup(b, &mut |_: &Event| {}).unwrap_err(),
    ] {
        let err = err.to_string();
        assert!(
            err.contains(&path.display().to_string()) && err.contains("is damaged"),
            "{err}"
        );
    }
    assert_eq!(target.log().len(), before, "{:?}", target.log());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "[{");
}

/// The report, whether a wait was announced, whether the framework runs afterwards.
fn device_id_after_a_pulled_cable(command: &str, stay_gone: bool) -> (Report, bool, bool) {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    target.disconnect_on(command, 1);
    if stay_gone {
        target.stay_gone();
    }
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::DeviceId]);
    let mut waited = false;
    let report = run_restore(j, &mut |e: &Event| {
        waited |= matches!(e, Event::Waiting { reason } if reason.contains("Plug it back in"));
    })
    .unwrap();
    (report, waited, target.framework_running())
}

#[test]
fn a_black_screen_is_announced_and_explained() {
    let (report, waited, running) = device_id_after_a_pulled_cable("start", false);
    assert!(waited && running);
    assert_eq!(report.exit_code(), 0, "{report:?}");

    let (report, waited, running) = device_id_after_a_pulled_cable("start", true);
    assert!(waited && !running);
    assert_eq!(report.exit_code(), 1, "{report:?}");
    assert!(
        report.items[0]
            .warnings
            .iter()
            .any(|w| w.contains("run phonehop check")),
        "{report:?}"
    );
}

#[test]
fn device_ids_that_may_be_missing_say_so() {
    let (report, _, running) = device_id_after_a_pulled_cable("stop", false);
    assert!(running);
    assert!(
        matches!(&report.items[0].outcome, Outcome::Failed { error } if error.contains("run the restore again")),
        "{report:?}"
    );
}
