//! What a restore takes from a backup, and what it refuses.

use std::path::{Path, PathBuf};

use crate::Error;
use crate::category::device_id::SSAID_PATH;
use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::{plan_restore, run_backup, run_restore, select};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::{AppRecord, BackupDir, CategoryRecord, Manifest, Password};
use crate::model::capability::{Availability, CategoryState};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::phone::RootMode;
use crate::model::report::Outcome;
use crate::test_support::{
    CAMERA, CHAT, EVERYTHING, app_phone, confirmed, full_backup, job, restore_job, rooted_target,
    source_phone, store,
};

#[test]
fn device_id_is_left_out_unless_asked_for() {
    let states: Vec<CategoryState> = CategoryId::ALL
        .into_iter()
        .map(|category| CategoryState {
            category,
            availability: Availability::Available,
        })
        .collect();
    let (sel, _) = select(&states, None);
    assert!(!sel.contains(&CategoryId::DeviceId) && sel.contains(&CategoryId::Apps));
    let (sel, _) = select(&states, Some(&[CategoryId::DeviceId]));
    assert_eq!(sel, vec![CategoryId::DeviceId]);
}

/// A series is what its name says: a wrong category must not get Wi-Fi or device IDs
/// past `--only photos`.
#[test]
fn parts_with_the_wrong_category_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let mut m: Manifest = dir.read_json("manifest.json").unwrap();
    for p in m.parts.iter_mut() {
        if p.series == "wifi" || p.series == "deviceid" {
            p.category = CategoryId::Photos;
        }
    }
    let target = rooted_target();
    let p = plan_restore(target.info(), &m, true, Some(&[CategoryId::Photos]), None).unwrap();
    assert!(p.wifi.is_empty() && p.deviceid.is_empty(), "{p:?}");
    assert_eq!(p.media.len(), 1);
    let names: Vec<&str> = p.rejected.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(names, ["wifi", "deviceid"]);
}

#[test]
fn picked_apps_limit_the_device_ids_too() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    dev.install_app(FakeApp::new("org.example.notes", 1));
    let mut j = job(&dev, tmp.path());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(EVERYTHING.to_vec());
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::Apps, CategoryId::DeviceId]);
    j.apps = Some(vec!["org.example.notes".into()]);
    run_restore(j, &mut |_: &Event| {}).unwrap();
    let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
    assert!(!ssaid.contains(CHAT), "{ssaid}");
}

#[test]
fn photos_and_files_cannot_be_swapped() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let mut m: Manifest = dir.read_json("manifest.json").unwrap();
    for p in m.parts.iter_mut().filter(|p| p.series == "media/Download") {
        p.category = CategoryId::Photos;
    }
    let target = rooted_target();
    let p = plan_restore(target.info(), &m, true, Some(&[CategoryId::Photos]), None).unwrap();
    assert_eq!(p.media.len(), 1, "{:?}", p.media);
    assert_eq!(p.rejected.len(), 1);
}

#[test]
fn the_plan_says_what_will_happen_and_refuses_unknown_apps() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let d = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let m: Manifest = d.read_json("manifest.json").unwrap();
    let target = rooted_target();
    let p = plan_restore(target.info(), &m, true, Some(&EVERYTHING[..]), None).unwrap();
    assert_eq!(
        (p.installs(), p.permission_apps(), p.data_apps()),
        (1, 1, 1)
    );
    assert!(!p.wifi.is_empty() && !p.deviceid.is_empty() && p.media.len() == 2);
    let unknown = ["com.not.there".to_string()];
    let err = plan_restore(target.info(), &m, true, None, Some(&unknown[..]));
    assert!(matches!(err, Err(Error::Usage(_))));
}

/// Contacts, calls, calendar and messages go between the folders and Wi-Fi, in the order of a
/// job, not of the backup. How many there are is known before anything is read.
#[test]
fn the_four_kinds_have_their_place_and_their_counts_in_the_plan() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let mut m: Manifest = dir.read_json("manifest.json").unwrap();
    let kinds = [CategoryId::Messages, CategoryId::Contacts];
    m.categories.retain(|r| !kinds.contains(&r.category));
    for (c, count) in kinds.into_iter().zip([4_321, 312]) {
        m.categories
            .push(CategoryRecord::new(c, true, None).counting(Some(count)));
    }
    let target = rooted_target();
    let mut p = plan_restore(target.info(), &m, true, Some(&EVERYTHING[..]), None).unwrap();
    let counts: Vec<_> = p.counts.iter().map(|(c, n)| (*c, *n)).collect();
    assert_eq!(
        counts,
        [(CategoryId::Contacts, 312), (CategoryId::Messages, 4_321)]
    );

    let part = p.wifi[0].clone();
    for c in kinds {
        p.phone_data.insert(c, vec![part.clone()]);
    }
    let names: Vec<String> = p.items().into_iter().map(|(name, _)| name).collect();
    let end = ["files:Download", "contacts", "messages", "wifi", "deviceid"];
    assert_eq!(names[names.len() - 5..], end, "{names:?}");

    // Nothing but messages is still something to restore.
    let nothing = plan_restore(target.info(), &m, true, Some(&[]), None).unwrap();
    assert!(nothing.is_empty());
    let mut messages = nothing;
    messages.phone_data = p.phone_data;
    assert!(!messages.is_empty());
}

/// A plain backup of photos and one app whose manifest was then edited by hand: names
/// read from a backup are untrusted input.
fn edited_backup(dir: &Path, edit: impl FnOnce(&mut AppRecord)) -> PathBuf {
    let src = source_phone();
    src.install_app(store());
    src.install_app(
        FakeApp::new(CHAT, 7)
            .granted_now(&[CAMERA])
            .from_store("com.android.vending"),
    );
    let mut j = job(&src, dir);
    j.only = Some(vec![
        CategoryId::Photos,
        CategoryId::Apps,
        CategoryId::Permissions,
    ]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let path = backup.join("manifest.json");
    let mut m: Manifest = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut m.apps[0]);
    std::fs::write(&path, serde_json::to_vec_pretty(&m).unwrap()).unwrap();
    backup
}

fn plain_target() -> FakeDevice {
    let t = FakeDevice::android(35).with_root(RootMode::Adbd);
    t.install_app(store());
    t
}

#[test]
fn an_invalid_package_name_in_a_backup_fails_its_items_and_reaches_no_command() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = edited_backup(tmp.path(), |a| a.package = "../../system\n;reboot".into());
    let target = plain_target();
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 2, "{report:?}");
    for c in ["apps:", "permissions:"] {
        let i = report
            .items
            .iter()
            .find(|i| i.item.starts_with(c))
            .unwrap_or_else(|| panic!("{c} {report:?}"));
        assert!(!i.item.contains('\n'), "{i:?}");
        assert!(
            matches!(&i.outcome, Outcome::Failed { error } if error.contains("not a valid Android package name")),
            "{i:?}"
        );
    }
    assert!(
        target
            .log()
            .iter()
            .all(|c| !c.contains("reboot") && !c.contains("../")),
        "{:?}",
        target.log()
    );
    assert!(
        target.exists(&format!("{R}/DCIM/Camera/a.jpg")),
        "the rest still runs"
    );
}

/// The installer is only a link to a store: a name that is no app is left out, and never
/// reaches a phone command.
#[test]
fn an_invalid_installer_in_a_backup_is_left_out_with_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = edited_backup(tmp.path(), |a| {
        a.installer = Some("com.android.vending --user 10".into())
    });
    let target = plain_target();
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let i = report
        .items
        .iter()
        .find(|i| i.item == "apps:com.example.chat")
        .unwrap();
    assert!(matches!(i.outcome, Outcome::Done { .. }), "{i:?}");
    assert_eq!(
        i.warnings,
        [
            "installed without a store: the backup names \"com.android.vending --user 10\" as its store, which is no app"
        ]
    );
    assert_eq!(target.app(CHAT).unwrap().installer, None);
    assert!(
        target.log().iter().all(|c| !c.contains("--user 10")),
        "{:?}",
        target.log()
    );
}

/// A damaged series of a category nobody picked does not fail the restore.
#[test]
fn a_damaged_series_that_was_not_picked_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let mut m: Manifest = dir.read_json("manifest.json").unwrap();
    for p in m.parts.iter_mut().filter(|p| p.series == "wifi") {
        p.category = CategoryId::Calls;
    }
    let target = rooted_target();
    let p = plan_restore(target.info(), &m, true, Some(&[CategoryId::Photos]), None).unwrap();
    assert!(p.rejected.is_empty(), "{:?}", p.rejected);
    let p = plan_restore(target.info(), &m, true, Some(&[CategoryId::Wifi]), None).unwrap();
    assert_eq!(p.rejected.len(), 1, "{:?}", p.rejected);
}

/// A backup of device IDs alone has no app records; `--apps` still picks among its IDs.
#[test]
fn picked_apps_work_with_a_backup_of_device_ids_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    let mut j = job(&dev, tmp.path());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(vec![CategoryId::DeviceId]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::DeviceId]);
    j.apps = Some(vec![CHAT.into()]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
    assert!(ssaid.contains(CHAT), "{ssaid}");
}

/// The size a restore announces is what it will write.
#[test]
fn the_restore_total_counts_only_what_was_picked() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let total = |only: &[CategoryId]| {
        let target = rooted_target();
        let mut j = confirmed(&target, &backup);
        j.only = Some(only.to_vec());
        let mut total = None;
        run_restore(j, &mut |e: &Event| {
            if let Event::Started { total_bytes, .. } = e {
                total = Some(*total_bytes);
            }
        })
        .unwrap();
        total.unwrap()
    };
    let photos = total(&[CategoryId::Photos]);
    let with_apps = total(&[CategoryId::Photos, CategoryId::Apps]);
    assert!(photos < with_apps, "{photos} {with_apps}");
}
