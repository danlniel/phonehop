//! The gallery refresh after a restore or a move: Android's media scan can take longer than
//! it is worth waiting for (an Android 11 emulator in CI once let it run into the 600 s of a
//! short command, twice in one run, with nothing on the screen).

use std::time::Duration;

use crate::device::STORAGE_ROOT as R;
use crate::engine::{TransferJob, run_restore, run_transfer};
use crate::fake_phone::FakeDevice;
use crate::journal::Journal;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{ItemReport, Outcome, Report};
use crate::test_support::{backup_of, camera_phone, restore_job, source_phone};

fn restore_to(target: &FakeDevice) -> (Report, Vec<Event>) {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let mut events = Vec::new();
    let job = restore_job(target, &backup, None);
    let report = run_restore(job, &mut |e: &Event| events.push(e.clone())).unwrap();
    (report, events)
}

fn scan(report: &Report) -> &ItemReport {
    report
        .items
        .iter()
        .find(|i| i.item == "media-scan")
        .unwrap()
}

/// Where in `events` the first one that `f` picks is.
fn at(events: &[Event], f: impl Fn(&Event) -> bool) -> usize {
    events.iter().position(f).unwrap_or(usize::MAX)
}

/// Before the scan starts, a person reads what the phone is doing, in plain words.
fn said_before_the_scan_ended(events: &[Event], words: &str) {
    let said = at(
        events,
        |e| matches!(e, Event::Notice { message } if message.contains(words)),
    );
    let started = at(
        events,
        |e| matches!(e, Event::ItemStarted { item, .. } if item == "media-scan"),
    );
    let ended = at(
        events,
        |e| matches!(e, Event::ItemFinished { report } if report.item == "media-scan"),
    );
    assert!(said < ended && started < said, "{words:?} in {events:#?}");
}

#[test]
fn a_media_scan_that_never_answers_is_a_warning_not_a_wait_of_ten_minutes() {
    for sdk in [29, 30, 34] {
        let target = FakeDevice::android(sdk).with_serial("NEW01");
        target.media_scan_never_answers();
        let (report, events) = restore_to(&target);
        assert_eq!(report.exit_code(), 0, "{report:#?}");
        let scan = scan(&report);
        assert!(matches!(scan.outcome, Outcome::Done { .. }), "{scan:?}");
        let warned = scan.warnings.join(" ");
        assert!(
            warned.contains("may take a few minutes, or a restart of the phone"),
            "{scan:?}"
        );
        // Its own limit, once: no second wait, and the 600 s of a short command not at all.
        let waits = target.media_scan_waits();
        assert_eq!(waits.len(), 1, "API {sdk}: {waits:?}");
        assert!(
            waits[0].is_some_and(|d| d <= Duration::from_secs(120)),
            "API {sdk}: {waits:?}"
        );
        // The files are on the phone: nothing else is sent for them.
        let log = target.log();
        assert!(
            log.iter().all(|c| !c.contains("MEDIA_SCANNER_SCAN_FILE")),
            "{log:#?}"
        );
        said_before_the_scan_ended(
            &events,
            "The phone is adding the restored files to its gallery",
        );
    }
}

/// A scan that answers in time is said too, and ends as before.
#[test]
fn the_media_scan_says_what_it_does() {
    for sdk in [28, 30, 34] {
        let target = FakeDevice::android(sdk).with_serial("NEW01");
        let (report, events) = restore_to(&target);
        assert_eq!(report.exit_code(), 0, "{report:#?}");
        let scan = scan(&report);
        assert_eq!(
            scan.outcome,
            Outcome::Done {
                detail: "gallery and file apps will show the restored files".into()
            }
        );
        assert!(scan.warnings.is_empty(), "{scan:?}");
        said_before_the_scan_ended(
            &events,
            "The phone is adding the restored files to its gallery",
        );
    }
}

/// The scan runs on after phonehop stopped waiting; the files are still checked once more.
#[test]
fn files_are_checked_again_after_a_scan_that_never_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("a.mp4", 20_000), ("b.mp4", 20_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(30);
    target.media_scan_never_answers();
    target.empty_at_gallery_refresh(&format!("{R}/DCIM/Camera/b.mp4"));
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 2, "{report:#?}");
    match &scan(&report).outcome {
        Outcome::Failed { error } => assert!(
            error.contains("DCIM/Camera/b.mp4") && !error.contains("a.mp4"),
            "{error}"
        ),
        other => panic!("{other:?}"),
    }
}

/// A phone lost during the scan is waited for and the scan runs again, as before.
#[test]
fn a_phone_lost_during_the_scan_is_still_waited_for() {
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.disconnect_on(
        "content call --uri content://media --method scan_volume --arg external_primary",
        1,
    );
    let (report, events) = restore_to(&target);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert!(scan(&report).warnings.is_empty(), "{report:#?}");
    let lost = events.iter().filter(|e| {
        matches!(e, Event::Waiting { reason } if reason.contains("connection to phone NEW01 was lost"))
    });
    assert_eq!(lost.count(), 1, "{events:#?}");
}

/// In a move the new phone does it, with the moved files.
#[test]
fn in_a_move_the_new_phone_adds_the_moved_files() {
    let tmp = tempfile::tempdir().unwrap();
    let old = camera_phone(&[("a.jpg", 1_000)]).with_serial("OLD01");
    let new = FakeDevice::android(30).with_serial("NEW01");
    new.media_scan_never_answers();
    let mut j = TransferJob::new(&old, &new);
    j.staging = tmp.path().join("staging");
    j.free_space = |_| Ok(u64::MAX);
    j.target.journal = Journal::new(tmp.path().join(".state"));
    j.target.reconnect_timeout = Duration::from_millis(10);
    j.target.only = Some(vec![CategoryId::Photos]);
    let mut events = Vec::new();
    let report = run_transfer(j, &mut |e: &Event| events.push(e.clone())).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    said_before_the_scan_ended(
        &events,
        "The new phone is adding the moved files to its gallery",
    );
    let warned = scan(&report).warnings.join(" ");
    assert!(
        warned.contains("the moved files") && warned.contains("the new phone"),
        "{warned}"
    );
}
