//! Permissions at a restore, on phones that refuse them.

use std::path::{Path, PathBuf};

use crate::category::apps::PLAY_PROTECT_KEY;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::engine::{RestoreJob, run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{CAMERA, CHAT, chat, job, restore_job, store};

const MAPS: &str = "org.example.maps";
const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
const SWITCH: &str = "USB debugging (Security settings)";

/// Two apps with a granted permission each, backed up without root.
fn backup(dir: &Path) -> PathBuf {
    let src = FakeDevice::android(34);
    src.install_app(store());
    src.install_app(chat());
    src.install_app(FakeApp::new(MAPS, 3).granted_now(&[FINE]));
    let mut j = job(&src, dir);
    j.only = Some(vec![CategoryId::Apps, CategoryId::Permissions]);
    run_backup(j, &mut |_: &Event| {}).unwrap().0
}

fn target() -> FakeDevice {
    let t = FakeDevice::android(35).with_serial("NEW01");
    t.install_app(store());
    t
}

fn restore<'a>(t: &'a FakeDevice, backup: &Path) -> RestoreJob<'a> {
    let mut j = restore_job(t, backup, None);
    j.only = Some(vec![CategoryId::Apps, CategoryId::Permissions]);
    j
}

/// The report and the notices.
fn run(j: RestoreJob<'_>) -> (Report, Vec<String>) {
    let mut notices = Vec::new();
    let report = run_restore(j, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    })
    .unwrap();
    (report, notices)
}

fn outcome<'a>(report: &'a Report, name: &str) -> &'a Outcome {
    let found = report.items.iter().find(|i| i.item == name);
    &found
        .unwrap_or_else(|| panic!("{name}: {report:?}"))
        .outcome
}

/// A Xiaomi phone with "USB debugging (Security settings)" off refuses every grant.
#[test]
fn every_permission_refused_is_a_failure_with_one_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let b = backup(tmp.path());
    let t = target();
    t.refuses_usb_security_settings();
    let (report, notices) = run(restore(&t, &b));
    assert_eq!(report.exit_code(), 2, "{report:?}");
    for app in [CHAT, MAPS] {
        match outcome(&report, &CategoryId::Permissions.item(app)) {
            Outcome::Failed { error } => {
                assert_eq!(error, "the phone granted 0 of 1 permissions")
            }
            o => panic!("{app}: {o:?}"),
        }
    }
    let hints: Vec<&String> = notices.iter().filter(|n| n.contains(SWITCH)).collect();
    assert_eq!(hints.len(), 1, "{notices:?}");
    assert!(t.app(CHAT).unwrap().granted.is_empty());
}

/// One refused permission stays a warning (spec §8.6).
#[test]
fn some_permissions_granted_is_done_with_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FakeDevice::android(34);
    src.install_app(chat().granted_now(&[FINE]));
    let mut j = job(&src, tmp.path());
    j.only = Some(vec![CategoryId::Apps, CategoryId::Permissions]);
    let b = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let t = target();
    // The phone has a newer version that no longer asks for the location.
    let mut newer = chat();
    newer.version_code = 8;
    newer.requested = vec![CAMERA.into()];
    newer.granted.clear();
    t.install_app(newer);
    let (report, notices) = run(restore(&t, &b));
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let item = report
        .items
        .iter()
        .find(|i| i.item == CategoryId::Permissions.item(CHAT))
        .unwrap();
    assert!(
        matches!(&item.outcome, Outcome::Done { detail } if detail == "1 of 2 granted"),
        "{item:?}"
    );
    assert_eq!(item.warnings.len(), 1, "{item:?}");
    assert!(notices.iter().all(|n| !n.contains(SWITCH)), "{notices:?}");
}

/// Nothing was asked of the phone, so nothing was refused.
#[test]
fn an_app_that_asks_for_none_of_them_any_more_is_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let b = backup(tmp.path());
    let t = target();
    let mut newer = chat();
    newer.version_code = 8;
    newer.requested.clear();
    newer.granted.clear();
    t.install_app(newer);
    let (report, _) = run(restore(&t, &b));
    assert_eq!(report.exit_code(), 0, "{report:?}");
    match outcome(&report, &CategoryId::Permissions.item(CHAT)) {
        Outcome::Skipped { reason } => {
            assert_eq!(
                reason,
                "this version of the app asks for none of these permissions"
            )
        }
        o => panic!("{o:?}"),
    }
}

/// adb before 35.0.1 ends with 0 when it loses the phone: an answer cut short is no refusal.
/// The phone is back at once, and is asked again.
#[test]
fn a_grant_answer_that_old_adb_cut_short_is_asked_again() {
    for bytes in [0, "@ok android.permission.CAMERA\n".len()] {
        let tmp = tempfile::tempdir().unwrap();
        let b = backup(tmp.path());
        let t = target();
        t.cut_next_answer_to("sh -c 'p=", bytes, 0);
        let (report, _) = run(restore(&t, &b));
        assert_eq!(report.exit_code(), 0, "{bytes}: {report:?}");
        for app in [CHAT, MAPS] {
            let item = CategoryId::Permissions.item(app);
            let o = outcome(&report, &item);
            assert!(
                matches!(o, Outcome::Done { detail } if detail == "1 of 1 granted"),
                "{o:?}"
            );
        }
    }
}

/// The list of permissions the app asks for, cut short: not "asks for none of them".
#[test]
fn a_cut_answer_about_the_installed_app_is_asked_again() {
    let dump = target();
    dump.install_app(chat());
    let out = dump
        .run(&Cmd::new("dumpsys").args(["package", CHAT]))
        .unwrap()
        .text();
    let at = out.find("requested permissions:\n").unwrap() + "requested permissions:\n".len();
    let tmp = tempfile::tempdir().unwrap();
    let b = backup(tmp.path());
    let t = target();
    t.cut_next_answer_to(&format!("dumpsys package {CHAT}"), at, 0);
    let (report, _) = run(restore(&t, &b));
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let o = outcome(&report, &CategoryId::Permissions.item(CHAT));
    assert!(
        matches!(o, Outcome::Done { detail } if detail == "1 of 1 granted"),
        "{o:?}"
    );
}

/// The phone refused to pause Play Protect, so nothing is to be put back: no entry stays
/// behind to be "undone" by every later run.
#[test]
fn a_play_protect_pause_the_phone_refuses_leaves_nothing_to_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let b = backup(tmp.path());
    let t = target();
    t.set_setting("global", PLAY_PROTECT_KEY, "1");
    t.refuses_usb_security_settings();
    let mut j = restore(&t, &b);
    j.pause_play_protect = true;
    let journal = j.journal.clone();
    let (_, notices) = run(j);
    let refused: Vec<&String> = notices
        .iter()
        .filter(|n| n.contains("Play Protect"))
        .collect();
    assert_eq!(refused.len(), 1, "{notices:?}");
    assert!(refused[0].contains(SWITCH), "{refused:?}");
    let hints = notices.iter().filter(|n| n.contains(SWITCH));
    assert_eq!(hints.count(), 1, "one hint per job: {notices:?}");
    assert!(journal.pending("NEW01").unwrap().is_empty());
    assert_eq!(t.setting("global", PLAY_PROTECT_KEY).as_deref(), Some("1"));

    let (_, again) = run(restore(&t, &b));
    assert!(
        again.iter().all(|n| !n.contains("could not undo")),
        "{again:?}"
    );
}
