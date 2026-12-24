//! Stopping a job on the user's word (spec §6.6): between two files, an install that began
//! is finished, and the same job run again goes on from there.

use std::time::Duration;

use crate::device::STORAGE_ROOT as R;
use crate::engine::{TransferJob, run_backup, run_restore, run_transfer};
use crate::journal::Journal;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::stop::StopFlag;
use crate::test_support::{CHAT, app_phone, backup_of, camera_phone, job, restore_job};

const MB: usize = 1024 * 1024;

fn outcome<'a>(items: &'a [crate::model::report::ItemReport], item: &str) -> &'a Outcome {
    let found = items.iter().find(|i| i.item == item);
    &found.unwrap_or_else(|| panic!("no {item}")).outcome
}

/// The first photo is being sent when the user stops: it arrives whole, the others do not
/// start, and the next restore brings them.
#[test]
fn a_restore_stops_between_two_files_and_the_next_one_goes_on() {
    let tmp = tempfile::tempdir().unwrap();
    let source = camera_phone(&[("a.jpg", 3 * MB / 2), ("b.jpg", 3 * MB / 2), ("c.jpg", 10)]);
    let backup = backup_of(&source, tmp.path(), None);
    let target = crate::fake_phone::FakeDevice::android(34).with_serial("NEW01");
    let mut j = restore_job(&target, &backup, None);
    let stop = StopFlag::default();
    j.stop = stop.clone();
    let report = run_restore(j, &mut |e: &Event| {
        if matches!(e, Event::Progress { .. }) {
            stop.stop();
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 1, "{report:#?}");
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    assert!(
        matches!(outcome(&report.items, "photos:DCIM"), Outcome::Failed { error } if error == "stopped by you"),
        "{report:#?}"
    );
    let a = target.file(&format!("{R}/DCIM/Camera/a.jpg")).unwrap();
    assert_eq!(a.0.len(), 3 * MB / 2);
    assert!(!target.exists(&format!("{R}/DCIM/Camera/c.jpg")));

    let again = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(again.exit_code(), 0, "{again:#?}");
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        let file = target.file(&format!("{R}/DCIM/Camera/{name}"));
        let source_file = source.file(&format!("{R}/DCIM/Camera/{name}"));
        assert_eq!(file, source_file, "{name}");
    }
}

/// Stopped while an app installs: the install ends, nothing after it starts, and nothing is
/// left open on the new phone.
#[test]
fn a_transfer_stops_after_the_app_it_installs() {
    let tmp = tempfile::tempdir().unwrap();
    let old = app_phone().with_serial("OLD01");
    let new = crate::fake_phone::FakeDevice::android(35).with_serial("NEW01");
    let mut j = TransferJob::new(&old, &new);
    j.staging = tmp.path().join("staging");
    j.free_space = |_| Ok(u64::MAX);
    j.target.journal = Journal::new(tmp.path().join(".state"));
    j.target.reconnect_timeout = Duration::from_millis(10);
    j.target.only = Some(vec![CategoryId::Apps, CategoryId::Photos]);
    let stop = StopFlag::default();
    j.target.stop = stop.clone();
    let report = run_transfer(j, &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { item, .. } if item.starts_with("apps:")) {
            stop.stop();
        }
    })
    .unwrap();
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    assert!(matches!(
        outcome(&report.items, &CategoryId::Apps.item(CHAT)),
        Outcome::Done { .. }
    ));
    assert!(
        matches!(outcome(&report.items, "photos:DCIM"), Outcome::Skipped { reason } if reason.contains("stopped before")),
        "{report:#?}"
    );
    assert!(new.app(CHAT).is_some());
    let journal = Journal::new(tmp.path().join(".state"));
    assert!(journal.pending("NEW01").unwrap().is_empty());
    assert!(!tmp.path().join("staging/OLD01").exists());
}

/// A backup stopped in a folder throws that folder's half-read part away.
#[test]
fn a_stopped_backup_keeps_no_half_read_part() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = camera_phone(&[("a.jpg", 10), ("b.jpg", 10)]);
    dev.put_file(&format!("{R}/Download/doc.pdf"), b"pdf", 1);
    let mut j = job(&dev, tmp.path());
    let stop = StopFlag::default();
    j.stop = stop.clone();
    let (dir, report) = run_backup(j, &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { item, .. } if item == "photos:DCIM") {
            stop.stop();
        }
    })
    .unwrap();
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    assert!(matches!(
        outcome(&report.items, "photos:DCIM"),
        Outcome::Failed { error } if error == "stopped by you"
    ));
    assert!(matches!(
        outcome(&report.items, "files:Download"),
        Outcome::Skipped { .. }
    ));
    let media: Vec<_> =
        std::fs::read_dir(dir.join("media")).map_or(Vec::new(), |d| d.flatten().collect());
    assert!(media.is_empty(), "{media:?}");
}

/// Stopped between two photos of a move: the old phone's stream is given up on at once, not
/// read to its end (adb would read all of it, spec §14 S20).
#[test]
fn a_stopped_move_abandons_the_old_phones_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let files = [("a.jpg", 3 * MB / 2), ("b.jpg", 3 * MB / 2), ("c.jpg", 10)];
    let old = camera_phone(&files).with_serial("OLD01");
    let new = crate::fake_phone::FakeDevice::android(35).with_serial("NEW01");
    let mut j = TransferJob::new(&old, &new);
    j.staging = tmp.path().join("staging");
    j.free_space = |_| Ok(u64::MAX);
    j.target.journal = Journal::new(tmp.path().join(".state"));
    j.target.reconnect_timeout = Duration::from_millis(10);
    j.target.only = Some(vec![CategoryId::Photos]);
    let stop = StopFlag::default();
    j.target.stop = stop.clone();
    let report = run_transfer(j, &mut |e: &Event| {
        if matches!(e, Event::Progress { .. }) {
            stop.stop();
        }
    })
    .unwrap();
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    assert!(new.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    assert!(!new.exists(&format!("{R}/DCIM/Camera/c.jpg")));
    let abandoned = old.abandoned();
    assert_eq!(abandoned.len(), 1, "{abandoned:?}");
    assert!(abandoned[0].ends_with(" ./DCIM"), "{abandoned:?}");
}

/// Stopped in a folder of a backup: the phone's stream is given up on at once, too.
#[test]
fn a_stopped_backup_abandons_its_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = camera_phone(&[("a.jpg", 10), ("b.jpg", 10)]);
    let mut j = job(&dev, tmp.path());
    let stop = StopFlag::default();
    j.stop = stop.clone();
    let (_, report) = run_backup(j, &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { item, .. } if item == "photos:DCIM") {
            stop.stop();
        }
    })
    .unwrap();
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    let abandoned = dev.abandoned();
    assert_eq!(abandoned.len(), 1, "{abandoned:?}");
    assert!(abandoned[0].contains("DCIM"), "{abandoned:?}");
}
