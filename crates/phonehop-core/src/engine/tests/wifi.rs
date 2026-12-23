//! Wi-Fi networks at a restore. Android writes a new network to its store some seconds after
//! it was added; a device ID restore stops Android before that, and the network is lost.

use std::time::Duration;

use crate::category::wifi::STORE_NEW;
use crate::engine::run_restore;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{confirmed, full_backup, rooted_target};

fn wifi(report: &Report) -> &crate::model::report::ItemReport {
    let found = report.items.iter().find(|i| i.item == "wifi");
    found.unwrap_or_else(|| panic!("{report:?}"))
}

/// Seen on an Android 17 emulator: "wifi 2 networks added", and 18 s later the network was
/// gone after a device ID restore in the same run.
#[test]
fn a_network_android_saves_late_survives_the_device_id_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.saves_wifi_after(3);
    let report = run_restore(confirmed(&target, &backup), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let w = wifi(&report);
    assert!(matches!(w.outcome, Outcome::Done { .. }), "{w:?}");
    assert!(w.warnings.is_empty(), "{w:?}");
    assert_eq!(target.framework_stops(), 1, "the device IDs were restored");
    let names: Vec<String> = target.wifi_networks().into_iter().map(|n| n.0).collect();
    assert_eq!(names, ["Home"]);
}

#[test]
fn a_network_android_has_not_saved_in_time_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.saves_wifi_after(u32::MAX);
    let mut j = confirmed(&target, &backup);
    j.wifi_save_timeout = Duration::from_millis(50);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    let w = wifi(&report);
    assert!(matches!(w.outcome, Outcome::Done { .. }), "{w:?}");
    assert_eq!(
        w.warnings,
        [
            "Home: Android had not saved it yet when phonehop went on to the device IDs, whose restore restarts its screen, so it may be gone: look on the phone"
        ]
    );
}

/// Without a device ID restore, nothing stops Android: no wait, no root read.
#[test]
fn only_a_device_id_restore_waits_for_the_networks() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.saves_wifi_after(u32::MAX);
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::Wifi]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(wifi(&report).warnings.is_empty(), "{report:?}");
    assert!(
        target.log().iter().all(|c| !c.contains(STORE_NEW)),
        "{:?}",
        target.log()
    );
}
