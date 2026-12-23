//! Phones with more than one user: a work profile, Samsung's Secure Folder, a child's or a
//! guest's account. phonehop backs up and restores the apps of the phone's owner (user 0).

use crate::device::STORAGE_ROOT as R;
use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::survey::survey;
use crate::test_support::{CHAT, apps_restore, chat, job, store};

const WORK: &str = "com.work.mail";

fn item<'a>(report: &'a Report, name: &str) -> &'a Outcome {
    let found = report.items.iter().find(|i| i.item == name);
    &found
        .unwrap_or_else(|| panic!("{name}: {report:?}"))
        .outcome
}

/// Secure Folder (user 150) on Android 13 and newer: Android refuses to tell the shell about
/// that user, so a list of every user's apps fails.
fn phone_with_a_secure_folder(sdk: u32) -> FakeDevice {
    let d = FakeDevice::android(sdk);
    d.add_private_user(150);
    d
}

#[test]
fn a_secure_folder_does_not_stop_a_backup() {
    for sdk in [33, 34, 36] {
        let tmp = tempfile::tempdir().unwrap();
        let src = phone_with_a_secure_folder(sdk);
        src.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        src.install_app(store());
        src.install_app(chat());
        let (_, report) = run_backup(job(&src, tmp.path()), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk}: {report:?}");
        let apk = item(&report, &CategoryId::Apps.item(CHAT));
        assert!(matches!(apk, Outcome::Done { .. }), "{sdk}: {apk:?}");
        assert!(
            report.items.iter().any(|i| i.item == "photos:DCIM"),
            "{sdk}"
        );
    }
}

#[test]
fn a_secure_folder_does_not_stop_check() {
    let d = phone_with_a_secure_folder(34);
    d.install_app(chat());
    let s = survey(&d).unwrap();
    let names: Vec<&str> = s.apps.iter().map(|a| a.package()).collect();
    assert_eq!(names, [CHAT]);
}

#[test]
fn a_secure_folder_does_not_stop_a_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let target = phone_with_a_secure_folder(34).with_serial("NEW01");
    let report = run_restore(apps_restore(tmp.path(), &target), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(target.app(CHAT).is_some());
}

/// An app that only the work profile has: not the user's, and not backed up as a failure.
#[test]
fn an_app_of_another_user_alone_is_left_out_of_a_backup() {
    for sdk in [28, 33, 34] {
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(sdk);
        src.add_user(10);
        src.install_app(chat());
        src.install_app(FakeApp::new(WORK, 3).for_users(&[10]));
        let (_, report) = run_backup(job(&src, tmp.path()), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk}: {report:?}");
        assert!(
            report.items.iter().all(|i| !i.item.contains(WORK)),
            "{sdk}: {report:?}"
        );
    }
}

/// The work profile has the app; the owner gets it from the backup all the same.
#[test]
fn an_app_of_another_user_alone_is_installed_for_the_owner() {
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.add_user(10);
    let mut theirs = chat();
    theirs.installer = None;
    target.install_app(theirs.for_users(&[10]));
    let report = run_restore(apps_restore(tmp.path(), &target), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let apk = item(&report, &CategoryId::Apps.item(CHAT));
    assert!(matches!(apk, Outcome::Done { .. }), "{apk:?}");
    assert_eq!(target.app(CHAT).unwrap().users, [0, 10]);
}

/// Without a user, Android installs an app for every user of the phone.
#[test]
fn a_restored_app_is_installed_for_the_owner_only() {
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.add_user(10);
    target.add_user(11);
    let report = run_restore(apps_restore(tmp.path(), &target), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(target.app(CHAT).unwrap().users, [0]);
}
