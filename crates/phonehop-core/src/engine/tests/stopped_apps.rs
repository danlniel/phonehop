//! App data is copied from stopped apps. Android then switches off what the stopped app did
//! for the user: its keyboard is no longer the default one, its accessibility service is off.
//! phonehop puts these settings back, also after a crash.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::Password;
use crate::journal::{Journal, recover};
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::phone::RootMode;
use crate::test_support::{confirmed, job};

const KEYS: &str = "com.example.keys";
const PASS: &str = "com.example.pass";
const IME: &str = "com.example.keys/.Ime";
const SERVICES: &str = "com.example.pass/.Fill:com.other.reader/.Reader";
const SECURE: [&str; 3] = [
    "default_input_method",
    "enabled_accessibility_services",
    "accessibility_enabled",
];

/// A rooted phone whose keyboard and one accessibility service come from apps with data.
fn phone(serial: &str) -> FakeDevice {
    let d = FakeDevice::android(34)
        .with_serial(serial)
        .with_root(RootMode::Adbd);
    for p in [KEYS, PASS] {
        d.install_app(FakeApp::new(p, 1));
        d.put_file(&format!("/data/data/{p}/files/a.txt"), b"a", 1_600_000_000);
    }
    d.set_setting("secure", SECURE[0], IME);
    d.set_setting("secure", SECURE[1], SERVICES);
    d.set_setting("secure", SECURE[2], "1");
    d
}

fn settings(d: &FakeDevice) -> Vec<Option<String>> {
    SECURE.iter().map(|k| d.setting("secure", k)).collect()
}

fn before() -> Vec<Option<String>> {
    [IME, SERVICES, "1"].map(|v| Some(v.to_string())).to_vec()
}

fn backup_job<'a>(d: &'a FakeDevice, dir: &Path) -> crate::engine::BackupJob<'a> {
    let mut j = job(d, dir);
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(vec![CategoryId::Apps, CategoryId::AppData]);
    j
}

#[test]
fn the_fake_phone_switches_them_off_like_android() {
    let d = phone("A");
    for p in [KEYS, PASS] {
        let stop = Cmd::new("am").args(["force-stop", p]).root();
        assert_eq!(d.run(&stop).unwrap().code, 0);
    }
    assert_eq!(
        settings(&d),
        [
            Some("com.android.inputmethod.latin/.LatinIME".into()),
            Some("com.other.reader/.Reader".into()),
            Some("1".into())
        ]
    );
}

#[test]
fn a_backup_with_app_data_puts_the_keyboard_and_accessibility_back() {
    let tmp = tempfile::tempdir().unwrap();
    let d = phone("A");
    let mut notices = Vec::new();
    let (_, report) = run_backup(backup_job(&d, tmp.path()), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(settings(&d), before());
    assert_eq!(
        notices,
        [
            "Android stopped 2 apps to copy their data. They get no alarms or messages until you open them once."
        ]
    );
    let journal = Journal::new(tmp.path().join(".state"));
    assert!(journal.pending("A").unwrap().is_empty());
}

#[test]
fn one_stopped_app_is_one() {
    let tmp = tempfile::tempdir().unwrap();
    let d = phone("A");
    let mut j = backup_job(&d, tmp.path());
    j.apps = Some(vec![KEYS.into()]);
    let mut notices = Vec::new();
    run_backup(j, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    })
    .unwrap();
    assert_eq!(
        notices,
        [
            "Android stopped 1 app to copy its data. It gets no alarms or messages until you open it once."
        ]
    );
}

#[test]
fn a_backup_without_app_data_stops_nothing_and_says_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let d = phone("A");
    let mut j = backup_job(&d, tmp.path());
    j.only = Some(vec![CategoryId::Apps]);
    let mut notices = Vec::new();
    run_backup(j, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    })
    .unwrap();
    assert!(notices.is_empty(), "{notices:?}");
    assert!(d.log().iter().all(|c| !c.contains("force-stop")));
}

#[test]
fn a_restore_of_app_data_puts_the_keyboard_and_accessibility_back() {
    let tmp = tempfile::tempdir().unwrap();
    let d = phone("A");
    let backup = run_backup(backup_job(&d, tmp.path()), &mut |_: &Event| {})
        .unwrap()
        .0;
    let target = phone("NEW01");
    let mut j = confirmed(&target, &backup);
    j.only = Some(vec![CategoryId::Apps, CategoryId::AppData]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(target.log().iter().any(|c| c.contains("force-stop")));
    assert_eq!(settings(&target), before());
}

/// phonehop is killed after it stopped the keyboard app: its next run puts them back.
#[test]
fn after_a_crash_the_next_run_puts_them_back() {
    let tmp = tempfile::tempdir().unwrap();
    let d = phone("A");
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        run_backup(backup_job(&d, tmp.path()), &mut |e: &Event| {
            if let Event::ItemFinished { report } = e {
                assert_ne!(report.item, CategoryId::AppData.item(KEYS), "killed");
            }
        })
    }));
    assert!(crashed.is_err());
    assert_ne!(settings(&d), before(), "the keyboard is off now");
    let journal = Journal::new(tmp.path().join(".state"));
    recover(&d, &journal).unwrap();
    assert_eq!(settings(&d), before());
    assert!(journal.pending("A").unwrap().is_empty());
}
