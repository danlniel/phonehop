//! Installing the backup's apps: in which order, and with which store.

use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::test_support::{CHAT, apps_restore, job, restore_job};

const FDROID: &str = "org.fdroid.fdroid";
const NOTES: &str = "com.example.notes";
const AURORA: &str = "com.aurora.store";

/// F-Droid is in the backup, and so are apps from it. They come first by name; they must
/// still be linked to their store at the end.
#[test]
fn a_store_in_the_backup_is_installed_before_its_apps() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FakeDevice::android(34);
    src.install_app(FakeApp::new(FDROID, 1));
    src.install_app(FakeApp::new(NOTES, 2).from_store(FDROID));
    let mut j = job(&src, tmp.path());
    j.only = Some(vec![CategoryId::Apps]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = FakeDevice::android(35).with_serial("NEW01");
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::Apps]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let notes = report
        .items
        .iter()
        .find(|i| i.item == CategoryId::Apps.item(NOTES))
        .unwrap();
    assert!(matches!(notes.outcome, Outcome::Done { .. }), "{notes:?}");
    assert!(notes.warnings.is_empty(), "{notes:?}");
    assert_eq!(
        target.app(NOTES).unwrap().installer.as_deref(),
        Some(FDROID)
    );
}

/// Aurora comes from F-Droid, and an app from Aurora: each store goes before its apps.
#[test]
fn a_store_from_another_store_in_the_backup_waits_for_that_one() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FakeDevice::android(34);
    src.install_app(FakeApp::new(FDROID, 1));
    src.install_app(FakeApp::new(AURORA, 4).from_store(FDROID));
    src.install_app(FakeApp::new(NOTES, 2).from_store(AURORA));
    let mut j = job(&src, tmp.path());
    j.only = Some(vec![CategoryId::Apps]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = FakeDevice::android(35).with_serial("NEW01");
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::Apps]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(
        report.items.iter().all(|i| i.warnings.is_empty()),
        "{report:?}"
    );
    assert_eq!(
        target.app(AURORA).unwrap().installer.as_deref(),
        Some(FDROID)
    );
    assert_eq!(
        target.app(NOTES).unwrap().installer.as_deref(),
        Some(AURORA)
    );
}

/// adb before 35.0.1 ends with 0 when it loses the phone: an APK cut short is no install.
/// The phone is back at once, and the install is tried again from the start.
#[test]
fn an_apk_that_old_adb_cut_short_is_sent_again() {
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(35).with_serial("NEW01");
    target.lose_next_install_write_after(10);
    let report = run_restore(apps_restore(tmp.path(), &target), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let apk = &report.items[0];
    assert!(matches!(apk.outcome, Outcome::Done { .. }), "{apk:?}");
    assert_eq!(target.app(CHAT).unwrap().version_code, 7);
    assert_eq!(target.open_sessions(), 0);
}
