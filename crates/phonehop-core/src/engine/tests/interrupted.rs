//! Pulled cables, stopped jobs, and what the next run finishes.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::device::framework::{SSAID_NEW, SSAID_PATH, swap_cmd};
use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::part_reader::open_part;
use crate::format::{BackupDir, Manifest, Password};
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
fn a_fourth_disconnect_stops_the_job_with_a_report() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.disconnect_next_stream(4);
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

/// Path, data and time of every entry in a backup, by series.
type Contents = BTreeMap<String, Vec<(String, Vec<u8>, u64)>>;

fn contents(backup: &Path) -> Contents {
    let pw = Password::new("pw");
    let dir = BackupDir::open(backup, Some(pw.clone())).unwrap();
    let mut all = Contents::new();
    for part in &dir.manifest().unwrap().parts {
        let mut tar = open_part(backup, part, Some(&pw)).unwrap();
        for entry in tar.entries().unwrap() {
            let mut e = entry.unwrap();
            let mut data = Vec::new();
            e.read_to_end(&mut data).unwrap();
            let path = e.path().unwrap().to_string_lossy().to_string();
            let entries = all.entry(part.series.clone()).or_default();
            entries.push((path, data, e.header().mtime().unwrap()));
        }
    }
    all
}

/// Every file in a backup's folder that holds data of the phone.
fn part_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            found.extend(part_files(&p));
        } else if p.to_string_lossy().contains(".tar.") {
            found.push(p);
        }
    }
    found
}

/// Every category that is read as a stream, each with a phone that has it.
fn streams() -> [(CategoryId, FakeDevice); 3] {
    [CategoryId::Photos, CategoryId::Apps, CategoryId::AppData].map(|c| (c, app_phone()))
}

fn backup_one(dev: &FakeDevice, dest: &Path, category: CategoryId) -> (PathBuf, Report, usize) {
    let mut j = job(dev, dest);
    j.only = Some(vec![category]);
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(1);
    let mut waited = 0;
    let (dir, report) = run_backup(j, &mut |e: &Event| {
        waited += usize::from(matches!(e, Event::Waiting { .. }));
    })
    .unwrap();
    (dir, report, waited)
}

#[test]
fn a_backup_cut_at_any_byte_is_whole_after_the_retry() {
    for (category, dev) in streams() {
        let clean = tempfile::tempdir().unwrap();
        let (clean, report, _) = backup_one(&dev, clean.path(), category);
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let clean = contents(&clean);
        assert!(clean.values().flatten().count() > 0);
        // In a header, between entries, in a file, and in the end of the archive.
        for at in [0, 1, 300, 512, 1_024, 1_540, 2_049] {
            let tmp = tempfile::tempdir().unwrap();
            dev.cut_next_backup_after(at);
            let (dir, report, waited) = backup_one(&dev, tmp.path(), category);
            assert_eq!((report.exit_code(), waited), (0, 1), "{category:?} {at}");
            assert!(contents(&dir) == clean, "{category:?} {at}");
            assert_eq!(part_files(&dir).len(), clean.len(), "{category:?} {at}");
        }
    }
}

#[test]
fn a_backup_cut_on_every_try_stops_and_leaves_no_parts() {
    for (category, dev) in streams() {
        let tmp = tempfile::tempdir().unwrap();
        for at in [1_540, 700, 0, 1_024] {
            dev.cut_next_backup_after(at);
        }
        let (dir, report, _) = backup_one(&dev, tmp.path(), category);
        assert_eq!(report.exit_code(), 1, "{category:?}");
        assert!(report.stopped.is_some(), "{category:?}");
        assert_eq!(part_files(&dir), Vec::<PathBuf>::new(), "{category:?}");
        assert!(contents(&dir).is_empty());
    }
}

#[test]
fn folders_that_were_not_reached_are_reported_with_an_event() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let dest = tempfile::tempdir().unwrap();
    let (source, target) = (source_phone(), FakeDevice::android(34));
    let mut finished = Vec::new();
    let mut sink = |e: &Event| {
        if let Event::ItemFinished { report } = e {
            finished.push(report.item.clone());
        }
    };
    for dev in [&source, &target] {
        dev.disconnect_next_stream(1);
        dev.stay_gone();
    }
    let reports = [
        run_backup(job(&source, dest.path()), &mut sink).unwrap().1,
        run_restore(restore_job(&target, &backup, None), &mut sink).unwrap(),
    ];
    for report in reports {
        let last = report.items.last().unwrap();
        assert_eq!(last.item, "files:Download");
        assert!(
            matches!(&last.outcome, Outcome::Skipped { reason } if reason.contains("stopped before")),
            "{last:?}"
        );
    }
    for item in ["photos:DCIM", "files:Download"] {
        let events = finished.iter().filter(|f| *f == item).count();
        assert_eq!(events, 2, "{item}: {finished:?}");
    }
}

#[test]
fn restore_retries_after_a_disconnect() {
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
    // First try breaks inside b.mp4; the others break earlier, inside a.mp4.
    target.cut_next_restore_after(3 * 512 + 20_480 + 512 + 8_000);
    for _ in 0..3 {
        target.cut_next_restore_after(3 * 512 + 8_000);
    }
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 1);
    let w = &report.items[0].warnings;
    for f in ["DCIM/Camera/a.mp4", "DCIM/Camera/b.mp4"] {
        assert!(w.iter().any(|x| x.contains(f)), "{f}: {w:?}");
    }
}

#[test]
fn a_file_the_retry_finished_is_not_named() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    // The first try breaks inside a.mp4; the retry finishes it.
    let whole = FakeDevice::android(34);
    whole.cut_next_restore_after(3 * 512 + 8_000);
    let report = run_restore(restore_job(&whole, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.items[0].warnings, Vec::<String>::new());
    // The same, but every retry breaks inside b.mp4.
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.cut_next_restore_after(3 * 512 + 8_000);
    for _ in 0..3 {
        target.cut_next_restore_after(3 * 512 + 20_480 + 512 + 8_000);
    }
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let w = &report.items[0].warnings;
    assert!(w.len() == 1 && w[0].contains("DCIM/Camera/b.mp4"), "{w:?}");
}

#[test]
fn the_attempt_that_wrote_most_counts_for_the_space_left() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("f1.jpg", 6_000), ("f2.jpg", 6_000)]);
    src.put_file(&format!("{R}/Download/d.pdf"), &[1u8; 6_000], 1);
    let backup = backup_of(&src, tmp.path(), None);
    // Every file takes 8 KiB. The first try sends both photos, the retry gives up in the
    // first one: 16 KiB may be used, not 8 and not 24. d.pdf needs 8 more.
    for (free_kb, fits) in [(20, false), (28, true)] {
        let target = FakeDevice::android(34).with_serial(&format!("FREE{free_kb}"));
        target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
        target.set_free_kb(free_kb);
        target.cut_next_restore_after(3 * 512 + 6_144 + 512 + 1_000);
        target.end_next_restore_after(3 * 512 + 1_000, 1);
        let mut j = restore_job(&target, &backup, None);
        j.space_reserve = 0;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        let arrived = target.exists(&format!("{R}/Download/d.pdf"));
        assert_eq!(arrived, fits, "{free_kb} {report:?}");
        assert_eq!(report.stopped.is_none(), fits, "{free_kb} {report:?}");
    }
}

#[test]
fn the_gallery_is_not_refreshed_without_a_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(usize::MAX); // DCIM goes through
    target.cut_next_restore_after(600);
    target.stay_gone();
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert!(matches!(report.items[0].outcome, Outcome::Done { .. }));
    assert_eq!(report.items.last().unwrap().item, "files:Download");
    let log = target.log();
    assert!(log.iter().all(|c| !c.starts_with("content ")), "{log:?}");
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
    target.end_next_restore_after(3 * 512 + 8_000, 2);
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

/// Journal entries for the next restore of the same backup.
fn left_to_finish(target: &FakeDevice, backup: &Path) -> usize {
    let j = crate::journal::Journal::new(backup.parent().unwrap().join(".state"));
    j.pending(&target.info().serial).unwrap().len()
}

#[test]
fn a_file_only_the_first_attempt_sent_is_left_to_finish() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("v.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(3 * 512 + 8_000);
    target.end_next_restore_after(0, 1);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!((report.exit_code(), &report.stopped), (2, &None));
    assert_eq!(left_to_finish(&target, &backup), 1);
}

#[test]
fn a_job_that_stopped_is_left_to_finish() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("f.jpg", 3_000)]);
    src.put_file(&format!("{R}/Download/d.pdf"), &[1u8; 6_000], 1);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
    // f.jpg fits. d.pdf does not, and none of it is sent: no file is cut short.
    target.set_free_kb(8);
    let mut j = restore_job(&target, &backup, None);
    j.space_reserve = 0;
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(matches!(report.items[0].outcome, Outcome::Done { .. }));
    assert_eq!(report.stopped.as_deref(), Some("the phone is full"));
    assert_eq!(left_to_finish(&target, &backup), 1);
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

/// A restore of device IDs that loses the phone at the switch to the new file: the report,
/// and how often the user was asked to plug the phone in.
fn device_ids_with_a_cable_pulled_at_the_switch(
    switched: bool,
    stay_gone: bool,
) -> (Report, usize, FakeDevice) {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    let switch = swap_cmd(SSAID_NEW, SSAID_PATH).render();
    if switched {
        target.lose_the_answer_to(&switch);
    } else {
        target.disconnect_on(&switch, 1);
    }
    if stay_gone {
        target.stay_gone();
    }
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::DeviceId]);
    let mut waited = 0;
    let report = run_restore(j, &mut |e: &Event| {
        let asks = matches!(e, Event::Waiting { reason } if reason.contains("Plug it back in"));
        waited += usize::from(asks);
    })
    .unwrap();
    (report, waited, target)
}

/// The phone finishes the switch without the cable, so the IDs are in.
#[test]
fn device_ids_that_are_in_are_not_called_missing() {
    let (report, waited, target) = device_ids_with_a_cable_pulled_at_the_switch(true, false);
    assert_eq!((report.exit_code(), waited), (0, 1), "{report:?}");
    assert!(target.framework_running());
    assert_eq!(target.framework_stops(), 1);
}

#[test]
fn device_ids_that_are_missing_say_so() {
    let (report, waited, target) = device_ids_with_a_cable_pulled_at_the_switch(false, false);
    assert!(
        matches!(&report.items[0].outcome, Outcome::Failed { error } if error.contains("run the restore again")),
        "{report:?}"
    );
    assert_eq!(waited, 1);
    assert!(target.framework_running());
    assert!(!target.exists(SSAID_NEW));
}

#[test]
fn a_black_screen_is_explained_when_nobody_knows() {
    for switched in [false, true] {
        let (report, waited, target) = device_ids_with_a_cable_pulled_at_the_switch(switched, true);
        assert_eq!((report.exit_code(), waited), (1, 1), "{report:?}");
        let warnings = &report.items[0].warnings;
        assert!(
            warnings.iter().any(|w| w.contains("run phonehop check")),
            "{report:?}"
        );
        assert!(target.framework_running());
    }
}

/// The user saw a black screen and restarted the phone: `adb root` is over, and nobody can
/// look into the file. The IDs are there.
#[test]
fn device_ids_nobody_can_look_at_are_not_called_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    target.lose_the_answer_to(&swap_cmd(SSAID_NEW, SSAID_PATH).render());
    target.come_back_locked();
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::DeviceId]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    let Outcome::Failed { error } = &report.items[0].outcome else {
        panic!("{report:?}");
    };
    assert!(
        error.contains("could not check") && error.contains("root"),
        "{error}"
    );
    assert!(!error.contains("not there"), "{error}");
}

#[test]
fn an_android_that_returns_late_has_its_device_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    target.settings_late_after_start(100_000);
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::DeviceId]);
    j.framework_timeout = std::time::Duration::from_millis(100);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(
        matches!(&report.items[0].outcome, Outcome::Failed { error }
            if error.contains("are in place") && error.contains("restart the phone")),
        "{report:?}"
    );
}

/// An adb before 35.0.1 ends with 0 when it loses the phone, so a list that never arrived
/// looks like an empty phone.
#[test]
fn a_lost_list_of_folders_is_asked_for_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.cut_next_answer_to("ls -1a", 0, 0);
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Photos]);
    let (_, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0);
    assert!(
        report.items.iter().any(|i| i.item == "photos:DCIM"),
        "{report:?}"
    );
}
