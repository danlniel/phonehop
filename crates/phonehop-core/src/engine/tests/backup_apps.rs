//! Backups of apps that change on the phone while the backup runs, or that Android describes
//! in unusual words.

use crate::engine::run_backup;
use crate::fake_phone::FakeApp;
use crate::format::BackupDir;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::model::report::{ItemReport, Report};
use crate::test_support::{CHAT, chat, job, source_phone};

fn item<'a>(report: &'a Report, name: &str) -> &'a ItemReport {
    let found = report.items.iter().find(|i| i.item == name);
    found.unwrap_or_else(|| panic!("{name}: {report:?}"))
}

/// The photos take hours, and the phone is charging: the store updates the app meanwhile,
/// which moves its APK files to a new folder.
#[test]
fn an_app_updated_during_the_backup_is_backed_up_in_its_new_version() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    src.install_app(chat());
    src.updates_app_at_next_read(CHAT);
    let (dir, report) = run_backup(job(&src, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let apk = item(&report, &CategoryId::Apps.item(CHAT));
    assert!(
        matches!(&apk.outcome, Outcome::Done { detail } if detail.starts_with("1.8 ")),
        "{apk:?}"
    );
    let manifest = BackupDir::open(&dir, None).unwrap().manifest().unwrap();
    assert_eq!(manifest.apps[0].version_code, 8);
}

#[test]
fn an_app_removed_during_the_backup_is_skipped_with_the_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    src.install_app(chat());
    src.removes_app_at_next_read(CHAT);
    let (_, report) = run_backup(job(&src, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    for c in [CategoryId::Apps, CategoryId::Permissions] {
        let i = item(&report, &c.item(CHAT));
        assert!(
            matches!(&i.outcome, Outcome::Skipped { reason } if reason == "the app was removed from the phone during the backup"),
            "{i:?}"
        );
    }
}

/// `pm` names any text as an app's installer; Android's own `android` is no app name. The
/// backup keeps none, so that every phonehop can restore the app.
#[test]
fn an_installer_that_is_no_app_is_left_out_of_the_backup_with_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    src.install_app(FakeApp::new(CHAT, 7).from_store("android"));
    let (dir, report) = run_backup(job(&src, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let apk = item(&report, &CategoryId::Apps.item(CHAT));
    assert!(matches!(apk.outcome, Outcome::Done { .. }), "{apk:?}");
    assert_eq!(
        apk.warnings,
        ["its installer \"android\" is no app, so it is restored without a store"]
    );
    let manifest = BackupDir::open(&dir, None).unwrap().manifest().unwrap();
    assert_eq!(manifest.apps[0].installer, None);
}
