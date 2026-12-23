//! Installing the backup's apps: in which order, and with which store.

use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::test_support::{job, restore_job};

const FDROID: &str = "org.fdroid.fdroid";
const NOTES: &str = "com.example.notes";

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
