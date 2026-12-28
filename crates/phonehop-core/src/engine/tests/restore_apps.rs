//! Restores of apps, permissions, app data, Wi-Fi and device IDs.

use std::time::Duration;

use crate::category::apps::PLAY_PROTECT_KEY;
use crate::category::device_id::SSAID_PATH;
use crate::device::STORAGE_ROOT as R;
use crate::engine::{RestoreJob, run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::Password;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::phone::RootMode;
use crate::model::report::Outcome;
use crate::test_support::{
    CAMERA, CHAT, EVERYTHING, app_phone, apps_restore, confirmed, full_backup, job, restore_job,
    rooted_target, source_phone, store,
};

/// The reasons of a restore's Waiting events.
fn waits(job: RestoreJob<'_>) -> Vec<String> {
    let mut reasons = Vec::new();
    let report = run_restore(job, &mut |e: &Event| {
        if let Event::Waiting { reason } = e {
            reasons.push(reason.clone());
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    reasons
}

#[test]
fn an_install_the_phone_does_not_finish_names_the_app_once() {
    let message = format!(
        "Waiting for the phone: {CHAT} is not installed yet; if the phone asks about it (Play Protect), answer there"
    );
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(35).with_serial("NEW01");
    target.install_commits_take(Duration::from_millis(500));
    let mut j = apps_restore(tmp.path(), &target);
    j.install_notice_after = Duration::from_millis(5);
    assert_eq!(waits(j), vec![message.clone()]);

    // The phone is lost while it asks: the retry does not say it again.
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(35).with_serial("NEW01");
    target.install_commits_take(Duration::from_millis(500));
    target.lose_next_install_commit();
    let mut j = apps_restore(tmp.path(), &target);
    j.install_notice_after = Duration::from_millis(5);
    let got = waits(j);
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0], message);
    assert!(
        got[1].contains("connection to phone NEW01 was lost"),
        "{got:?}"
    );
}

#[test]
fn a_fast_install_does_not_mention_waiting() {
    let tmp = tempfile::tempdir().unwrap();
    let target = FakeDevice::android(35).with_serial("NEW01");
    let j = apps_restore(tmp.path(), &target);
    assert_eq!(waits(j), Vec::<String>::new());
}

#[test]
fn a_root_restore_runs_in_the_spec_order() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "apps:com.example.chat",
            "permissions:com.example.chat",
            "appdata:com.example.chat",
            "photos:DCIM",
            "files:Download",
            "media-scan",
            "wifi",
            "deviceid"
        ]
    );
    let app = target.app(CHAT).unwrap();
    assert_eq!(
        (app.version_code, app.installer.as_deref()),
        (7, Some("com.android.vending"))
    );
    assert_eq!(app.splits, vec!["config.de".to_string()]);
    assert_eq!(app.granted, vec![CAMERA.to_string()]);
    let hello = format!("/data/data/{CHAT}/files/hello.txt");
    assert_eq!(target.file(&hello).unwrap().0, b"hello");
    assert_eq!(target.owner(&hello), Some((app.uid, app.uid)));
    assert_eq!(target.wifi_networks()[0].0, "Home");
    let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
    assert!(
        ssaid.contains(&format!("name=\"{}\" value=\"abcdef0123456789\"", app.uid)),
        "{ssaid}"
    );
    assert!(target.framework_running());
    assert!(
        crate::journal::Journal::new(backup.parent().unwrap().join(".state"))
            .pending("NEW01")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn restoring_again_skips_the_installed_app_and_refreshes_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    let again = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    assert_eq!(again.exit_code(), 0, "{again:?}");
    match &again.items[0].outcome {
        Outcome::Skipped { reason } => {
            assert!(reason.contains("already has version 1.7"), "{reason}")
        }
        o => panic!("{o:?}"),
    }
    assert!(
        matches!(again.items[1].outcome, Outcome::Done { .. }),
        "permissions"
    );
    assert!(
        matches!(again.items[2].outcome, Outcome::Done { .. }),
        "app data"
    );
}

#[test]
fn an_unrooted_phone_gets_apps_permissions_and_wifi() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = FakeDevice::android(35).with_serial("PLAIN");
    target.install_app(store());
    let mut j = restore_job(&target, &backup, Some("pw"));
    j.confirm_app_data = Some(true);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let item = |n: &str| {
        report
            .items
            .iter()
            .find(|i| i.item == n)
            .unwrap_or_else(|| panic!("{n}: {report:?}"))
    };
    match &item("appdata").outcome {
        Outcome::Skipped { reason } => assert!(reason.contains("isn't rooted"), "{reason}"),
        o => panic!("{o:?}"),
    }
    assert!(matches!(
        item("apps:com.example.chat").outcome,
        Outcome::Done { .. }
    ));
    assert!(matches!(item("wifi").outcome, Outcome::Done { .. }));
    assert!(
        report.items.iter().all(|i| i.item != "deviceid"),
        "not asked for"
    );
    assert!(!target.exists(&format!("/data/data/{CHAT}/files/hello.txt")));
}

#[test]
fn an_app_for_a_newer_android_is_skipped_with_the_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    let mut app = FakeApp::new(CHAT, 7);
    app.min_sdk = 35;
    src.install_app(app);
    let mut j = job(&src, tmp.path());
    j.only = Some(vec![CategoryId::Apps]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = FakeDevice::android(34);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    match &report.items[0].outcome {
        Outcome::Skipped { reason } => {
            assert!(
                reason.contains("needs Android 15+, this phone has 14"),
                "{reason}"
            )
        }
        o => panic!("{o:?}"),
    }
    assert!(target.app(CHAT).is_none());
}

/// The install fails (another signer), so the phone keeps its older app, and the data
/// that app can still read.
#[test]
fn data_of_a_newer_version_never_goes_into_an_older_app() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 5).signed_by("someone-else"));
    let old = format!("/data/data/{CHAT}/files/old.txt");
    target.put_file(&old, b"old", 1);
    let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    let item = |n: &str| report.items.iter().find(|i| i.item == n).unwrap();
    assert!(matches!(
        item("apps:com.example.chat").outcome,
        Outcome::Failed { .. }
    ));
    match &item("appdata:com.example.chat").outcome {
        Outcome::Skipped { reason } => assert_eq!(
            reason,
            "the phone has an older version of this app (5) than the backup (7); its data was left as it is"
        ),
        o => panic!("{o:?}"),
    }
    assert_eq!(target.file(&old).unwrap().0, b"old");
    assert!(
        target.log().iter().all(|c| !c.contains("force-stop")),
        "{:?}",
        target.log()
    );
}

/// A wiped app is named right away, not only by the next run.
#[test]
fn a_half_replaced_app_says_what_to_do() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.fail_next_restore_exit(1);
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::Apps, CategoryId::AppData]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    let i = report
        .items
        .iter()
        .find(|i| i.item == "appdata:com.example.chat")
        .unwrap();
    assert!(matches!(i.outcome, Outcome::Failed { .. }), "{i:?}");
    assert!(
        i.warnings
            .iter()
            .any(|w| w.contains("clear the app's data")),
        "{i:?}"
    );
}

/// The update failed, so the app on the phone may be someone else's.
#[test]
fn an_app_whose_install_failed_gets_no_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(
        FakeApp::new(CHAT, 5)
            .signed_by("someone-else")
            .requesting(&[CAMERA]),
    );
    let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    let i = report
        .items
        .iter()
        .find(|i| i.item == "permissions:com.example.chat")
        .unwrap();
    assert!(
        matches!(&i.outcome, Outcome::Skipped { reason } if reason.contains("could not be installed")),
        "{i:?}"
    );
    assert!(target.app(CHAT).unwrap().granted.is_empty());
}

#[test]
fn an_app_whose_install_failed_gets_no_device_id() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 5).signed_by("someone-else"));
    let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
    assert!(!ssaid.contains(CHAT), "{ssaid}");
    let i = report.items.iter().find(|i| i.item == "deviceid").unwrap();
    assert!(
        i.warnings
            .iter()
            .any(|w| w.contains("could not be installed")),
        "{i:?}"
    );
}

/// Both replace what the phone has, so they need a yes. Without one they are skipped, as a
/// person who said no wants; when `--only` names them and nobody could be asked, they fail, so
/// that a script sees that they are missing (as contacts, review-04 M10).
#[test]
fn app_data_and_device_ids_need_confirmation() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    for (answer, named, ends) in [
        (None, false, "skipped"),
        (None, true, "failed"),
        (Some(false), false, "skipped"),
        (Some(false), true, "skipped"),
        (Some(true), true, "done"),
    ] {
        let target = rooted_target();
        let mut j = confirmed(&target, &backup);
        (j.confirm_app_data, j.confirm_device_id) = (answer, answer);
        if !named {
            j.only = None;
        }
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        let case = format!("{answer:?}, named {named}");
        // Device IDs come only when they are asked for.
        let items = if named {
            &["appdata:com.example.chat", "deviceid"][..]
        } else {
            &["appdata:com.example.chat"]
        };
        assert_eq!(
            report.items.iter().any(|i| i.item == "deviceid"),
            named,
            "{case}"
        );
        for n in items {
            let i = report.items.iter().find(|i| i.item == *n);
            let i = i.unwrap_or_else(|| panic!("{case}: {n} in {report:#?}"));
            match (&i.outcome, ends) {
                (Outcome::Skipped { reason }, "skipped")
                | (Outcome::Failed { error: reason }, "failed") => {
                    assert_eq!(reason, "needs confirmation (--yes)", "{case}: {i:?}")
                }
                (Outcome::Done { .. }, "done") => {}
                _ => panic!("{case}: {i:?}"),
            }
        }
        let code = if ends == "failed" { 2 } else { 0 };
        assert_eq!(report.exit_code(), code, "{case}: {report:#?}");
        assert_eq!(
            target.framework_stops(),
            u32::from(ends == "done"),
            "{case}"
        );
    }
}

#[test]
fn play_protect_is_paused_only_when_asked_and_always_put_back() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let asked = rooted_target();
    asked.set_setting("global", PLAY_PROTECT_KEY, "1");
    let mut j = confirmed(&asked, &backup);
    j.pause_play_protect = true;
    run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(
        asked
            .log()
            .iter()
            .any(|c| c == &format!("settings put global {PLAY_PROTECT_KEY} 0 && echo @ok"))
    );
    assert_eq!(
        asked.setting("global", PLAY_PROTECT_KEY).as_deref(),
        Some("1")
    );
    let not_asked = rooted_target().with_serial("OTHER");
    not_asked.set_setting("global", PLAY_PROTECT_KEY, "1");
    run_restore(confirmed(&not_asked, &backup), &mut |_: &Event| {}).unwrap();
    assert!(
        !not_asked
            .log()
            .iter()
            .any(|c| c.starts_with("settings put"))
    );
}

/// With `su`, only the commands that ask for root have it.
#[test]
fn a_phone_rooted_with_su_gets_everything_back() {
    let tmp = tempfile::tempdir().unwrap();
    let source = app_phone().with_root(RootMode::Su);
    let mut b = job(&source, tmp.path());
    b.only = Some(EVERYTHING.to_vec());
    b.password = Some(Password::new("pw"));
    b.work_factor = Some(1);
    let (backup, report) = run_backup(b, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let target = rooted_target().with_root(RootMode::Su);
    let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    for item in ["apps", "permissions", "appdata"] {
        let item = format!("{item}:{CHAT}");
        let done = report.items.iter().find(|i| i.item == item).unwrap();
        assert!(matches!(done.outcome, Outcome::Done { .. }), "{done:?}");
    }
    let ssaid = String::from_utf8(target.file(SSAID_PATH).unwrap().0).unwrap();
    assert!(ssaid.contains("abcdef0123456789"), "{ssaid}");
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
}

/// App data fills the phone before the photos come: their room is measured again.
#[test]
fn photos_after_app_data_get_the_room_that_is_left() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    for name in ["f1.jpg", "f2.jpg", "f3.jpg"] {
        dev.put_file(&format!("{R}/DCIM/Camera/{name}"), &[3; 6_000], 1);
    }
    let mut j = job(&dev, tmp.path());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(vec![CategoryId::AppData, CategoryId::Photos]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::AppData, CategoryId::Photos]);
    j.space_reserve = 0;
    // Each photo takes 8 KiB: after the app data, room for two.
    let report = run_restore(j, &mut |e: &Event| {
        if let Event::ItemFinished { report } = e {
            if report.item.starts_with("appdata:") {
                target.set_free_kb(20);
            }
        }
    })
    .unwrap();
    assert_eq!(
        report.stopped.as_deref(),
        Some("the phone is full"),
        "{report:?}"
    );
    let restored = ["f1.jpg", "f2.jpg", "f3.jpg", "a.jpg"]
        .iter()
        .filter(|n| target.exists(&format!("{R}/DCIM/Camera/{n}")))
        .count();
    assert!(restored < 4, "{report:?}");
}
