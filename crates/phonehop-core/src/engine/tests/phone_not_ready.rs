//! A phone that answers adb but is of no use yet: it restarted, and is still starting, locked
//! or without root. And how often a lost phone is waited for.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::Error;
use crate::category::permissions::GRANT_SCRIPT;
use crate::device::cmd::Cmd;
use crate::device::framework::SSAID_NEW;
use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::{BackupJob, run_backup, run_restore, wait_for_phones};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::{BackupDir, Password, verify::verify};
use crate::journal::Change;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::phone::RootMode;
use crate::model::report::{ItemReport, Outcome, Report};
use crate::test_support::{
    CAMERA, CHAT, EVERYTHING, app_phone, backup_of, chat, confirmed, full_backup, job, restore_job,
    rooted_target, source_phone, store,
};

/// Something that happens to the phone.
type Fault = fn(&FakeDevice);

/// What a job said while it ran.
#[derive(Default)]
struct Said {
    waiting: Vec<String>,
    notices: Vec<String>,
    started: Vec<String>,
    finished: Vec<String>,
}

impl Said {
    fn note(&mut self, e: &Event) {
        match e {
            Event::Waiting { reason } => self.waiting.push(reason.clone()),
            Event::Notice { message } => self.notices.push(message.clone()),
            Event::Started { items, .. } => self.started.clone_from(items),
            Event::ItemFinished { report } => self.finished.push(report.item.clone()),
            _ => {}
        }
    }

    fn asked_to_unlock(&self) -> usize {
        self.waiting.iter().filter(|w| w.contains("Unlock")).count()
    }
}

/// Everything, encrypted; the phone gets enough time for a few looks.
fn everything<'a>(dev: &'a FakeDevice, dest: &Path) -> BackupJob<'a> {
    let mut j = job(dev, dest);
    j.only = Some(EVERYTHING.to_vec());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(1);
    j.reconnect_timeout = Duration::from_secs(1);
    j
}

fn item<'a>(report: &'a Report, name: &str) -> &'a ItemReport {
    let found = report.items.iter().find(|i| i.item == name);
    found.unwrap_or_else(|| panic!("{name} in {report:?}"))
}

fn error_of(item: &ItemReport) -> &str {
    match &item.outcome {
        Outcome::Failed { error } => error,
        other => panic!("{other:?}"),
    }
}

fn detail_of(item: &ItemReport) -> &str {
    match &item.outcome {
        Outcome::Done { detail } => detail,
        other => panic!("{other:?}"),
    }
}

fn backups_in(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
    entries
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("phonehop_")
        })
        .collect()
}

/// Its photos look like an empty folder, so the backup would be empty, and "OK".
#[test]
fn a_locked_phone_is_not_backed_up_as_an_empty_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.lock();
    let mut said = Said::default();
    let mut j = job(&dev, tmp.path());
    j.reconnect_timeout = Duration::from_millis(50);
    let err = run_backup(j, &mut |e: &Event| said.note(e)).unwrap_err();
    assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
    let err = err.to_string();
    assert!(
        err.contains("locked") && err.contains("Nothing was copied"),
        "{err}"
    );
    assert_eq!(said.asked_to_unlock(), 1, "{:?}", said.waiting);
    assert_eq!(backups_in(tmp.path()), Vec::<PathBuf>::new());
}

#[test]
fn a_backup_starts_as_soon_as_the_phone_is_unlocked() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.lock();
    let mut said = Said::default();
    let mut j = job(&dev, tmp.path());
    j.reconnect_timeout = Duration::from_secs(5);
    let (_, report) = run_backup(j, &mut |e: &Event| {
        said.note(e);
        if matches!(e, Event::Waiting { .. }) {
            dev.unlock();
        }
    })
    .unwrap();
    assert_eq!((report.exit_code(), said.waiting.len()), (0, 1));
    assert!(detail_of(item(&report, "photos:DCIM")).starts_with("1 files"));
}

#[test]
fn a_locked_phone_gets_no_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.lock();
    let mut said = Said::default();
    let mut j = restore_job(&target, &backup, None);
    j.reconnect_timeout = Duration::from_millis(50);
    let err = run_restore(j, &mut |e: &Event| said.note(e)).unwrap_err();
    assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
    assert_eq!(said.asked_to_unlock(), 1);

    let mut j = restore_job(&target, &backup, None);
    j.reconnect_timeout = Duration::from_secs(5);
    let report = run_restore(j, &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            target.unlock();
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
}

/// The phone restarts while its photos are read. adb is back long before the user has entered
/// the PIN.
#[test]
fn a_backup_goes_on_when_a_restarted_phone_is_unlocked() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone().with_root(RootMode::Su);
    dev.cut_next_backup_after(1_540);
    dev.come_back_locked();
    dev.starts_slowly(3);
    let mut said = Said::default();
    let mut j = everything(&dev, tmp.path());
    j.reconnect_timeout = Duration::from_secs(5);
    let (dir, report) = run_backup(j, &mut |e: &Event| {
        said.note(e);
        if matches!(e, Event::Waiting { reason } if reason.contains("Unlock")) {
            dev.unlock();
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    // Unplugged, starting, locked: each said once.
    assert_eq!(
        (said.waiting.len(), said.asked_to_unlock()),
        (3, 1),
        "{:?}",
        said.waiting
    );
    assert!(said.waiting[1].contains("starting"), "{:?}", said.waiting);
    assert!(detail_of(item(&report, "photos:DCIM")).starts_with("1 files"));
    assert!(detail_of(item(&report, "appdata:com.example.chat")).starts_with("1 files"));
    let dir = BackupDir::open(&dir, Some(Password::new("pw"))).unwrap();
    assert!(verify(&dir).unwrap().ok());
}

/// What a backup of photos says about a lost phone, in order. `restart`: the phone restarts, and
/// adb loses it once more while Android starts. Otherwise only the cable is out for a moment.
fn said_about_a_lost_phone(restart: bool) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.cut_next_backup_after(1_540);
    if restart {
        dev.come_back_locked();
        dev.starts_slowly(3);
    }
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Photos]);
    j.reconnect_timeout = Duration::from_secs(5);
    let mut said = Vec::new();
    let (_, report) = run_backup(j, &mut |e: &Event| match e {
        Event::Waiting { reason } => {
            said.push(reason.clone());
            if reason.contains("still starting") {
                dev.disconnect_next(1);
            } else if reason.contains("Unlock") {
                dev.unlock();
            }
        }
        Event::Notice { message } => said.push(message.clone()),
        Event::ItemFinished { report } if report.item == "photos:DCIM" => {
            said.push("done".into());
        }
        _ => {}
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    said
}

/// phonehop cannot tell a restart from a pulled cable. On a real phone (2026-12-24) it asked for
/// a cable that was plugged in, twice, and never said that the phone was back.
#[test]
fn a_lost_phone_is_told_right_for_a_restart_and_for_a_pulled_cable() {
    let fits_both = |line: &str| {
        line.contains("If the phone is restarting, leave the cable in")
            && line.contains("If the cable is out, plug it back in")
    };
    let is_back = |line: &str| line.contains("The phone is back") && line.contains("try 2 of 4");
    let said = said_about_a_lost_phone(false);
    assert!(
        matches!(&said[..], [lost, back, _] if fits_both(lost) && is_back(back)),
        "{said:?}"
    );
    let said = said_about_a_lost_phone(true);
    assert!(
        matches!(&said[..], [lost, starting, again, locked, back, _]
            if fits_both(lost)
                && starting.contains("still starting")
                && fits_both(again)
                && locked.contains("Unlock")
                && is_back(back)),
        "{said:?}"
    );
}

#[test]
fn a_backup_stops_when_nobody_unlocks_the_restarted_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone().with_root(RootMode::Su);
    dev.cut_next_backup_after(1_540);
    dev.come_back_locked();
    let mut said = Said::default();
    let (dir, report) =
        run_backup(everything(&dev, tmp.path()), &mut |e: &Event| said.note(e)).unwrap();
    assert_eq!(report.exit_code(), 1);
    assert_eq!(said.asked_to_unlock(), 1, "{:?}", said.waiting);
    assert!(said.notices.is_empty(), "not back: {:?}", said.notices);
    let stopped = report.stopped.as_deref().unwrap();
    assert!(
        stopped.contains("locked") && stopped.contains("run this again"),
        "{stopped}"
    );
    assert_eq!(error_of(item(&report, "photos:DCIM")), stopped);
    for i in &report.items[1..] {
        assert!(matches!(i.outcome, Outcome::Skipped { .. }), "{i:?}");
    }
    let dir = BackupDir::open(&dir, Some(Password::new("pw"))).unwrap();
    assert!(!verify(&dir).unwrap().ok());
}

/// `adb root` ends with a restart. Photos do not need it.
#[test]
fn without_root_a_backup_goes_on_with_what_needs_none() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    dev.cut_next_backup_after(1_540);
    dev.come_back_locked();
    let mut said = Said::default();
    let (_, report) = run_backup(everything(&dev, tmp.path()), &mut |e: &Event| {
        said.note(e);
        if matches!(e, Event::Waiting { reason } if reason.contains("Unlock")) {
            dev.unlock();
        }
    })
    .unwrap();
    assert_eq!(
        (report.exit_code(), &report.stopped),
        (2, &None),
        "{report:?}"
    );
    for name in ["photos:DCIM", "files:Download", "apps:com.example.chat"] {
        detail_of(item(&report, name));
    }
    for name in ["appdata:com.example.chat", "wifi", "deviceid"] {
        let error = error_of(item(&report, name));
        assert!(error.contains("root"), "{name}: {error}");
    }
    let about_root = |texts: &[String]| texts.iter().filter(|t| t.contains("root")).count();
    assert_eq!(about_root(&said.waiting), 1, "{:?}", said.waiting);
    assert_eq!(about_root(&said.notices), 1, "{:?}", said.notices);
}

#[test]
fn a_backup_waits_for_root_and_only_if_it_needs_it() {
    for (only, asks) in [(EVERYTHING.to_vec(), 1), (vec![CategoryId::Photos], 0)] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        dev.cut_next_backup_after(1_540);
        dev.come_back_locked();
        let mut j = everything(&dev, tmp.path());
        j.only = Some(only);
        j.reconnect_timeout = Duration::from_secs(5);
        let mut asked = 0;
        let (_, report) = run_backup(j, &mut |e: &Event| {
            if let Event::Waiting { reason } = e {
                if reason.contains("Unlock") {
                    dev.unlock();
                } else if reason.contains("root") {
                    asked += 1;
                    dev.adb_root_again();
                }
            }
        })
        .unwrap();
        assert_eq!((report.exit_code(), asked), (0, asks), "{report:?}");
    }
}

/// App data on the phone is deleted before the backup's arrives: not without root.
#[test]
fn a_restore_without_root_says_so_and_leaves_app_data_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.install_app(FakeApp::new(CHAT, 7));
    target.put_file(&format!("/data/data/{CHAT}/files/mine.txt"), b"mine", 1);
    target.disconnect_on("pm list packages --user 0 --show-versioncode", 1);
    target.come_back_locked();
    let mut j = confirmed(&target, &backup);
    j.reconnect_timeout = Duration::from_secs(1);
    let report = run_restore(j, &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            target.unlock();
        }
    })
    .unwrap();
    assert_eq!(
        (report.exit_code(), &report.stopped),
        (2, &None),
        "{report:?}"
    );
    for name in ["appdata:com.example.chat", "deviceid"] {
        let error = error_of(item(&report, name));
        assert!(error.contains("root"), "{name}: {error}");
    }
    assert!(target.exists(&format!("/data/data/{CHAT}/files/mine.txt")));
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    assert_eq!(target.framework_stops(), 0);
}

#[test]
fn a_phone_may_be_lost_three_times_during_an_item() {
    for (losses, exit) in [(3, 0), (4, 1)] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.disconnect_next_stream(losses);
        let mut said = Said::default();
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Photos, CategoryId::Files]);
        let (_, report) = run_backup(j, &mut |e: &Event| said.note(e)).unwrap();
        assert_eq!(report.exit_code(), exit, "{losses}: {report:?}");
        let tries: Vec<bool> = (2..=4)
            .map(|n| said.waiting[n - 2].contains(&format!("try {n} of 4")))
            .collect();
        assert_eq!(
            (said.waiting.len(), tries),
            (3, vec![true; 3]),
            "{:?}",
            said.waiting
        );
        if losses == 4 {
            let stopped = report.stopped.as_deref().unwrap();
            assert!(stopped.contains("disconnected 4 times"), "{stopped}");
            assert!(matches!(
                item(&report, "files:Download").outcome,
                Outcome::Skipped { .. }
            ));
        }
    }
}

fn three_photos(sdk: u32) -> FakeDevice {
    let dev = FakeDevice::android(sdk);
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        dev.put_file(&format!("{R}/DCIM/Camera/{name}"), &[1; 3_000], 1);
    }
    dev
}

/// Tar ends by itself then, with a whole archive of the few files it got.
#[test]
fn a_restart_that_tar_notices_before_adb_is_a_lost_phone() {
    for (sdk, files) in [(29, 1), (34, 0), (34, 1), (34, 2)] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = three_photos(sdk);
        dev.restarts_in_the_next_backup(files);
        let mut said = Said::default();
        let mut j = job(&dev, tmp.path());
        j.reconnect_timeout = Duration::from_secs(5);
        let (_, report) = run_backup(j, &mut |e: &Event| {
            said.note(e);
            if matches!(e, Event::Waiting { reason } if reason.contains("Unlock")) {
                dev.unlock();
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk} {files}: {report:?}");
        let photos = item(&report, "photos:DCIM");
        assert!(detail_of(photos).starts_with("3 files"), "{photos:?}");
        assert_eq!(photos.warnings, Vec::<String>::new());
        assert!(said.waiting[0].contains("try 2 of 4"), "{:?}", said.waiting);

        // The same, but nobody unlocks it.
        let tmp = tempfile::tempdir().unwrap();
        let dev = three_photos(sdk);
        dev.restarts_in_the_next_backup(files);
        let mut j = job(&dev, tmp.path());
        j.reconnect_timeout = Duration::from_millis(50);
        let (_, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 1, "{sdk} {files}: {report:?}");
        let error = error_of(item(&report, "photos:DCIM"));
        assert!(error.contains("locked"), "{error}");
    }
}

/// Android says that the phone is unlocked, so only a look at the storage can tell. Without a
/// wait all tries would be over in a moment.
#[test]
fn a_storage_that_stops_is_waited_for() {
    for sdk in [29, 34] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = three_photos(sdk);
        dev.storage_stops_in_the_next_backup(1, 12);
        let mut said = Said::default();
        let mut j = job(&dev, tmp.path());
        j.reconnect_timeout = Duration::from_secs(5);
        let (_, report) = run_backup(j, &mut |e: &Event| said.note(e)).unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk}: {report:?}");
        let photos = item(&report, "photos:DCIM");
        assert!(detail_of(photos).starts_with("3 files"), "{photos:?}");
        assert_eq!(photos.warnings, Vec::<String>::new());
        let told = said.waiting.iter().filter(|w| w.contains("storage"));
        assert_eq!(told.count(), 1, "{:?}", said.waiting);
    }
}

/// Whoever looks finds a storage that is there. Only tar's own words tell what happened.
#[test]
fn a_storage_that_is_back_at_once_costs_no_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = three_photos(34);
    dev.storage_stops_in_the_next_backup(1, 0);
    let (_, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let photos = item(&report, "photos:DCIM");
    assert!(detail_of(photos).starts_with("3 files"), "{photos:?}");
    assert_eq!(photos.warnings, Vec::<String>::new());
}

/// adb before 35.0.1 loses the phone after the whole archive, and with it tar's exit code.
/// The phone is back before phonehop looks.
#[test]
fn files_that_tar_names_are_in_the_report_also_without_its_exit_code() {
    for sdk in [29, 34] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = three_photos(sdk);
        dev.tar_cannot_open(&format!("{R}/DCIM/Camera/b.jpg"));
        dev.end_next_backup_after(usize::MAX, 0);
        let (_, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
        let photos = item(&report, "photos:DCIM");
        assert!(detail_of(photos).starts_with("2 files"), "{photos:?}");
        assert!(
            photos.warnings.iter().any(|w| w.contains("b.jpg")),
            "{sdk}: {photos:?}"
        );
    }
}

#[test]
fn a_restart_that_the_tar_of_a_restore_notices_is_a_lost_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&three_photos(34), tmp.path(), None);
    for (sdk, bytes) in [(29, 600), (29, 6_000), (34, 600), (34, 6_000)] {
        let target = FakeDevice::android(sdk);
        target.restarts_in_the_next_restore(bytes);
        let mut j = restore_job(&target, &backup, None);
        j.reconnect_timeout = Duration::from_secs(5);
        let mut said = Said::default();
        let report = run_restore(j, &mut |e: &Event| {
            said.note(e);
            if matches!(e, Event::Waiting { reason } if reason.contains("Unlock")) {
                target.unlock();
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk} {bytes}: {report:?}");
        assert!(said.waiting[0].contains("try 2 of 4"), "{:?}", said.waiting);
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            let file = target.file(&format!("{R}/DCIM/Camera/{name}")).unwrap();
            assert_eq!(file.0.len(), 3_000, "{sdk} {bytes} {name}");
        }
    }
}

/// While phonehop checks a folder of the backup, it does not look at the phone. Right after its
/// start Android says that it is unlocked, and refuses every new file.
#[test]
fn a_restart_while_the_backup_is_checked_is_noticed_before_the_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&three_photos(34), tmp.path(), None);
    let faults: [(Fault, Option<&str>); 3] = [
        (|dev| dev.takes_no_new_files_for(3), None),
        (|dev| dev.is_starting(3), Some("still starting")),
        (|dev| dev.lock(), Some("Unlock it")),
    ];
    for (fault, told) in faults {
        let target = FakeDevice::android(34);
        let mut j = restore_job(&target, &backup, None);
        j.reconnect_timeout = Duration::from_secs(5);
        let mut said = Said::default();
        let report = run_restore(j, &mut |e: &Event| {
            said.note(e);
            match e {
                Event::ItemStarted { .. } => fault(&target),
                Event::Waiting { reason } if reason.contains("Unlock it") => target.unlock(),
                _ => {}
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{told:?}: {report:?}");
        match told {
            Some(told) => assert!(said.waiting.iter().any(|w| w.contains(told)), "{told}"),
            None => assert_eq!(said.waiting, Vec::<String>::new()),
        }
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            let file = target.file(&format!("{R}/DCIM/Camera/{name}")).unwrap();
            assert_eq!(file.0.len(), 3_000, "{told:?} {name}");
        }
        // Nothing was sent to a phone that was not ready.
        let log = target.log();
        assert_eq!(log.iter().filter(|c| c.starts_with("tar -x")).count(), 1);
    }
}

/// The same with app data. A locked phone hides the app's folder: it would look as if the app
/// was not installed.
#[test]
fn a_restart_while_app_data_is_checked_is_noticed_before_the_old_data_goes() {
    let tmp = tempfile::tempdir().unwrap();
    let source = app_phone();
    let shared = format!("/data/media/0/Android/data/{CHAT}/files/x.txt");
    source.put_file(&shared, b"x", 1);
    let mut j = job(&source, tmp.path());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(vec![CategoryId::AppData]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let faults: [(&str, Fault); 3] = [
        ("no new files", |dev| dev.takes_no_new_files_for(3)),
        ("starting", |dev| dev.is_starting(3)),
        ("locked", |dev| dev.lock()),
    ];
    for (name, fault) in faults {
        let target = rooted_target();
        target.install_app(FakeApp::new(CHAT, 7));
        target.put_file(&format!("/data/data/{CHAT}/files/mine.txt"), b"mine", 1);
        let mut j = confirmed(&target, &backup);
        j.only = Some(vec![CategoryId::AppData]);
        j.reconnect_timeout = Duration::from_secs(5);
        let mut said = Said::default();
        let report = run_restore(j, &mut |e: &Event| {
            said.note(e);
            match e {
                Event::ItemStarted { .. } => fault(&target),
                Event::Waiting { reason } if reason.contains("Unlock it") => target.unlock(),
                _ => {}
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{name}: {report:?}");
        assert_eq!(said.waiting.is_empty(), name == "no new files", "{name}");
        assert!(target.exists(&format!("/data/data/{CHAT}/files/hello.txt")));
        assert!(!target.exists(&format!("/data/data/{CHAT}/files/mine.txt")));
        assert!(target.exists(&shared), "{name}");
        // Until the phone was ready, nothing was deleted.
        let log = target.log();
        let first = |c: &str| log.iter().position(|l| l.contains(c)).unwrap();
        assert!(first("content query") < first("rm -rf"), "{name}: {log:?}");
        assert_eq!(log.iter().filter(|c| c.contains("tar -x")).count(), 2);
    }
}

#[test]
fn a_file_that_cannot_be_read_is_no_lost_phone() {
    for sdk in [29, 34] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = three_photos(sdk);
        dev.tar_cannot_open(&format!("{R}/DCIM/Camera/b.jpg"));
        let mut said = Said::default();
        let (_, report) = run_backup(job(&dev, tmp.path()), &mut |e: &Event| said.note(e)).unwrap();
        assert_eq!(said.waiting, Vec::<String>::new());
        let photos = item(&report, "photos:DCIM");
        assert!(detail_of(photos).starts_with("2 files"), "{photos:?}");
        assert!(photos.warnings.iter().any(|w| w.contains("b.jpg")));
    }
}

/// Between two streams phonehop sends short commands. The cable does not care.
#[test]
fn a_cable_pulled_between_two_streams_of_a_backup_is_waited_for() {
    let dump = format!("dumpsys package {CHAT} && echo @ok");
    for command in [
        "find /storage/emulated/0 -mindepth 1 -maxdepth 1 -print0; echo @end $?",
        "du -s -k /storage/emulated/0/DCIM /storage/emulated/0/Download",
        "pm list packages --user 0 -3 -i -U --show-versioncode",
        dump.as_str(),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = app_phone();
        dev.disconnect_on(command, 1);
        let mut said = Said::default();
        let j = everything(&dev, tmp.path());
        let (_, report) = run_backup(j, &mut |e: &Event| said.note(e)).unwrap();
        assert!(
            dev.log().iter().any(|c| c == command),
            "{command}: {:#?}",
            dev.log()
        );
        assert_eq!(
            (report.exit_code(), said.waiting.len()),
            (0, 1),
            "{command}: {report:?}"
        );
    }
}

/// Restores everything to a phone that is lost once, when this command is sent.
fn restore_with_a_cable_pulled_at(commands: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let play_protect = "verifier_verify_adb_installs";
    for command in commands {
        let target = rooted_target();
        target.set_setting("global", play_protect, "1");
        target.disconnect_on(command, 1);
        let mut j = confirmed(&target, &backup);
        j.pause_play_protect = true;
        let journal = j.journal.clone();
        let mut said = Said::default();
        let report = run_restore(j, &mut |e: &Event| said.note(e)).unwrap();
        assert!(
            target.log().iter().any(|c| c == command),
            "{command}: {:#?}",
            target.log()
        );
        assert_eq!(
            (report.exit_code(), said.waiting.len()),
            (0, 1),
            "{command}: {report:?}"
        );
        let after = target.setting("global", play_protect);
        assert_eq!(after.as_deref(), Some("1"), "{command}");
        assert_eq!(journal.pending("NEW01").unwrap(), vec![], "{command}");
    }
}

#[test]
fn a_cable_pulled_around_the_installs_is_waited_for() {
    restore_with_a_cable_pulled_at(&[
        "df -k /storage/emulated/0",
        "pm list packages --user 0 --show-versioncode",
        "settings get global verifier_verify_adb_installs && echo @ok",
        "settings put global verifier_verify_adb_installs 0 && echo @ok",
        "settings put global verifier_verify_adb_installs 1 && echo @ok",
    ]);
}

#[test]
fn a_cable_pulled_between_the_other_steps_of_a_restore_is_waited_for() {
    let grant = Cmd::new("sh")
        .args(["-c", GRANT_SCRIPT, "sh", CHAT, CAMERA])
        .render();
    restore_with_a_cable_pulled_at(&[
        &format!("dumpsys package {CHAT} && echo @ok"),
        &grant,
        "content call --uri content://media --method scan_volume --arg external_primary",
        "sh", // it reads the Wi-Fi networks from its input
        "pm list packages --user 0 -U",
        &format!("restorecon {SSAID_NEW}"),
    ]);
}

/// The photos are there, the phone is not: Wi-Fi and the rest have nowhere to go.
#[test]
fn a_phone_that_stays_away_during_the_gallery_scan_stops_the_job() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    let scan = "content call --uri content://media --method scan_volume --arg external_primary";
    target.disconnect_on(scan, 1);
    target.stay_gone();
    let j = confirmed(&target, &backup);
    let journal = j.journal.clone();
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 1, "{report:?}");
    assert!(report.stopped.is_some());
    // Every file is whole, so the next run has nothing to say about a cut-short restore.
    assert_eq!(journal.pending("NEW01").unwrap(), vec![]);
    assert!(error_of(item(&report, "media-scan")).contains("restart the phone"));
    for name in ["wifi", "deviceid"] {
        assert!(matches!(
            item(&report, name).outcome,
            Outcome::Skipped { .. }
        ));
    }
}

/// Whoever reads the events can tick off every item, also in a job that stopped.
#[test]
fn every_item_of_a_job_gets_one_event_at_its_end() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    for stops in [false, true] {
        let dest = tempfile::tempdir().unwrap();
        let (source, target) = (app_phone(), rooted_target());
        if stops {
            for dev in [&source, &target] {
                dev.disconnect_next_stream(1);
                dev.stay_gone();
            }
        }
        let (mut of_backup, mut of_restore) = (Said::default(), Said::default());
        let j = everything(&source, dest.path());
        let backed_up = run_backup(j, &mut |e: &Event| of_backup.note(e)).unwrap().1;
        let j = confirmed(&target, &backup);
        let restored = run_restore(j, &mut |e: &Event| of_restore.note(e)).unwrap();
        for (said, report) in [(of_backup, backed_up), (of_restore, restored)] {
            assert_eq!(report.stopped.is_some(), stops);
            assert!(!said.started.is_empty());
            for name in &said.started {
                let ends = said.finished.iter().filter(|f| *f == name).count();
                assert_eq!(ends, 1, "{name}: {:?}", said.finished);
            }
            let reported: Vec<&String> = report.items.iter().map(|i| &i.item).collect();
            assert_eq!(said.finished.iter().collect::<Vec<_>>(), reported);
        }
    }
}

/// Nobody unlocks the phone again: there is no gallery to refresh.
#[test]
fn a_phone_that_stays_locked_gets_no_gallery_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.cut_next_restore_after(usize::MAX); // DCIM goes through
    target.cut_next_restore_after(600);
    target.come_back_locked();
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 1, "{report:?}");
    assert!(matches!(report.items[0].outcome, Outcome::Done { .. }));
    assert!(error_of(item(&report, "files:Download")).contains("locked"));
    assert!(report.items.iter().all(|i| i.item != "media-scan"));
    let log = target.log();
    assert!(
        log.iter().all(|c| !c.starts_with("content call")),
        "{log:?}"
    );
}

/// This step only makes a note when it fails. The phone is gone all the same.
#[test]
fn a_phone_lost_at_the_play_protect_step_stops_the_job() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    for (value, locked) in [(0, true), (1, true), (0, false), (1, false)] {
        let target = rooted_target();
        target.set_setting("global", "verifier_verify_adb_installs", "1");
        let put = format!("settings put global verifier_verify_adb_installs {value} && echo @ok");
        target.disconnect_on(&put, 1);
        if locked {
            target.come_back_locked();
        } else {
            target.stay_gone();
        }
        let mut j = confirmed(&target, &backup);
        j.pause_play_protect = true;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 1, "{value} {locked}: {report:?}");
        assert!(report.stopped.is_some(), "{value} {locked}: {report:?}");
        for name in ["photos:DCIM", "wifi", "deviceid"] {
            let i = item(&report, name);
            assert!(matches!(i.outcome, Outcome::Skipped { .. }), "{i:?}");
        }
        assert_eq!(target.framework_stops(), 0);
    }
}

/// On a locked phone the root app cannot ask its user, so phonehop found no root.
#[test]
fn root_that_answers_only_after_the_unlock_is_not_overlooked() {
    let unlock = |dev: &FakeDevice, e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            dev.unlock();
        }
    };
    // Without a password app data is left out anyway, also with root.
    for (only, password, stops) in [
        (None, true, true),
        (None, false, false),
        (Some(vec![CategoryId::Photos]), true, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.lock();
        dev.su_answers_once_unlocked();
        let mut j = job(&dev, tmp.path());
        j.only = only;
        j.password = password.then(|| Password::new("pw"));
        j.work_factor = Some(10);
        j.reconnect_timeout = Duration::from_secs(5);
        let result = run_backup(j, &mut |e: &Event| unlock(&dev, e));
        if stops {
            let err = result.unwrap_err();
            assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
            let err = err.to_string();
            assert!(
                err.contains("root") && err.contains("run this again"),
                "{err}"
            );
            assert_eq!(backups_in(tmp.path()), Vec::<PathBuf>::new());
        } else {
            assert_eq!(result.unwrap().1.exit_code(), 0);
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = FakeDevice::android(34);
    target.lock();
    target.su_answers_once_unlocked();
    let mut j = confirmed(&target, &backup);
    j.reconnect_timeout = Duration::from_secs(5);
    let err = run_restore(j, &mut |e: &Event| unlock(&target, e)).unwrap_err();
    assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");

    // A backup made without root holds nothing that needs it.
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.lock();
    target.su_answers_once_unlocked();
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::Photos, CategoryId::AppData]);
    j.reconnect_timeout = Duration::from_secs(5);
    let report = run_restore(j, &mut |e: &Event| unlock(&target, e)).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");

    // Before a move is planned (its preview, its question, the screen's offer), on either
    // phone; with a kept copy, the backup and the restore do not wait after that.
    let late_old = || {
        let old = source_phone().with_serial("OLD01");
        old.install_app(store());
        old.install_app(chat());
        (old, rooted_target())
    };
    let late_new = || {
        (
            app_phone().with_serial("OLD01"),
            FakeDevice::android(35).with_serial("NEW01"),
        )
    };
    for (which, (old, new), only, stops) in [
        ("old", late_old(), None, true),
        ("new", late_new(), None, true),
        ("new", late_new(), Some(vec![CategoryId::AppData]), true),
        // Root adds nothing to photos: nothing stops for it.
        ("old", late_old(), Some(vec![CategoryId::Photos]), false),
        (
            "new",
            late_new(),
            Some(vec![CategoryId::Photos, CategoryId::Files]),
            false,
        ),
    ] {
        let late = if which == "old" { &old } else { &new };
        late.lock();
        late.su_answers_once_unlocked();
        let waited = wait_for_phones(
            &old,
            &new,
            only.as_deref(),
            Duration::from_secs(5),
            &mut |e: &Event| unlock(late, e),
        );
        if stops {
            let err = waited.unwrap_err();
            assert!(matches!(err, Error::PhoneNotReady(_)), "{which}: {err:?}");
            let err = err.to_string();
            assert!(
                err.contains("root access only now") && err.contains("run this again"),
                "{which}: {err}"
            );
        } else {
            assert!(waited.is_ok(), "{which} {only:?}: {waited:?}");
        }
    }
}

/// Settings cannot be put back while Android starts.
#[test]
fn an_earlier_change_is_undone_when_the_phone_has_started() {
    for cable_is_pulled in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.set_setting("global", "verifier_verify_adb_installs", "0");
        dev.is_starting(3);
        let mut j = job(&dev, tmp.path());
        j.reconnect_timeout = Duration::from_secs(5);
        let change = Change::Setting {
            namespace: "global".into(),
            key: "verifier_verify_adb_installs".into(),
            old: Some("1".into()),
        };
        let journal = j.journal.clone();
        journal.record(&dev.info().serial, change).unwrap();
        if cable_is_pulled {
            dev.disconnect_on(
                "settings put global verifier_verify_adb_installs 1 && echo @ok",
                1,
            );
        }
        let mut said = Said::default();
        let (_, report) = run_backup(j, &mut |e: &Event| said.note(e)).unwrap();
        assert_eq!(report.exit_code(), 0);
        let now = dev.setting("global", "verifier_verify_adb_installs");
        assert_eq!(now.as_deref(), Some("1"), "{:?}", said.notices);
        assert_eq!(journal.pending(&dev.info().serial).unwrap(), vec![]);
        let undone = said.notices.iter().filter(|n| n.contains("set global"));
        assert_eq!(undone.count(), 1, "{:?}", said.notices);
    }
}

/// What the user did not agree to is skipped, so nobody has to run `adb root` for it.
#[test]
fn a_restore_waits_for_root_only_when_something_uses_it() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    for (agreed, asks) in [(true, 1), (false, 0)] {
        let target = rooted_target();
        target.end_adb_root();
        let mut j = confirmed(&target, &backup);
        (j.confirm_app_data, j.confirm_device_id) = (Some(agreed), Some(agreed));
        let mut said = Said::default();
        run_restore(j, &mut |e: &Event| said.note(e)).unwrap();
        assert_eq!(said.waiting.len(), asks, "{agreed}: {:?}", said.waiting);
    }
}

/// Its entry is forgotten by then, so no later run says it.
#[test]
fn what_was_undone_is_said_also_when_the_phone_is_lost_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    let j = job(&dev, tmp.path());
    let journal = j.journal.clone();
    let serial = &dev.info().serial;
    let temp = |name: &str| Change::PhoneTemp {
        path: format!("/data/local/tmp/phonehop/{name}"),
    };
    journal.record(serial, temp("one")).unwrap();
    journal.record(serial, temp("two")).unwrap();
    dev.disconnect_on("rm -rf /data/local/tmp/phonehop/two", 1);
    dev.stay_gone();
    let mut said = Said::default();
    let err = run_backup(j, &mut |e: &Event| said.note(e)).unwrap_err();
    assert!(matches!(err, Error::DeviceGone(_)), "{err:?}");
    assert_eq!(said.notices.len(), 1, "{:?}", said.notices);
    assert_eq!(journal.pending(serial).unwrap().len(), 1);
}

/// What `am` can say besides the states we know: a maker's own word, its service is busy, the
/// answer got lost, or it never came.
const UNCLEAR: [(i32, &str, &str); 5] = [
    (0, "RUNNING_MAKERS_WAY\n", ""),
    (
        224,
        "",
        "cmd: Failure calling service activity: Failed transaction",
    ),
    (127, "", "sh: am: not found"),
    (0, "", ""),
    (-1, "", "timed out"),
];

#[test]
fn an_unclear_answer_does_not_make_a_locked_phone_ready() {
    for (code, stdout, stderr) in UNCLEAR {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.lock();
        dev.is_unclear_about_its_user(1, code, stdout, stderr);
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Photos]);
        j.reconnect_timeout = Duration::from_secs(5);
        let mut said = Said::default();
        let (_, report) = run_backup(j, &mut |e: &Event| {
            said.note(e);
            if matches!(e, Event::Waiting { .. }) {
                dev.unlock();
            }
        })
        .unwrap();
        let i = item(&report, "photos:DCIM");
        assert!(matches!(i.outcome, Outcome::Done { .. }), "{code}: {i:?}");
        assert!(said.notices.is_empty(), "{:?}", said.notices);
    }
}

#[test]
fn a_locked_phone_that_never_says_so_is_not_copied() {
    for (code, stdout, stderr) in UNCLEAR {
        for restarts_later in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dev = source_phone();
            dev.is_unclear_about_its_user(u32::MAX, code, stdout, stderr);
            if restarts_later {
                dev.disconnect_next_stream(1);
                dev.come_back_locked();
            } else {
                dev.lock();
            }
            let mut j = job(&dev, tmp.path());
            j.only = Some(vec![CategoryId::Photos]);
            j.reconnect_timeout = Duration::from_millis(50);
            let result = run_backup(j, &mut |_: &Event| {});
            if restarts_later {
                let report = result.unwrap().1;
                let stopped = report.stopped.as_deref().unwrap_or_default();
                assert!(stopped.contains("unlock it"), "{code}: {report:?}");
                assert_eq!(report.exit_code(), 1);
            } else {
                let err = result.unwrap_err();
                assert!(matches!(err, Error::PhoneNotReady(_)), "{code}: {err:?}");
                let err = err.to_string();
                assert!(
                    err.contains("unlock it") && err.contains("Nothing was copied"),
                    "{err}"
                );
                assert_eq!(backups_in(tmp.path()), Vec::<PathBuf>::new());
            }
        }
    }
}

/// A maker may have changed the command. The user's folders are there only after the unlock.
#[test]
fn a_phone_with_an_unknown_lock_state_goes_by_its_storage() {
    for (code, stdout, stderr) in UNCLEAR {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.is_unclear_about_its_user(u32::MAX, code, stdout, stderr);
        dev.disconnect_next_stream(1); // it is asked again after that, but told only once
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Photos]);
        j.reconnect_timeout = Duration::from_millis(50);
        let mut said = Said::default();
        let (_, report) = run_backup(j, &mut |e: &Event| said.note(e)).unwrap();
        assert_eq!(report.exit_code(), 0, "{code}: {report:?}");
        assert!(matches!(
            item(&report, "photos:DCIM").outcome,
            Outcome::Done { .. }
        ));
        let about_lock = said.notices.iter().filter(|n| n.contains("lock state"));
        assert_eq!(about_lock.count(), 1, "{:?}", said.notices);
    }
}

/// The phone is not coming back: one wait is enough, also with Play Protect still off.
#[test]
fn a_job_that_has_stopped_waits_for_nothing_more() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let target = rooted_target();
    target.set_setting("global", "verifier_verify_adb_installs", "1");
    target.disconnect_next_stream(1); // the first install
    target.disconnect_on(
        "settings put global verifier_verify_adb_installs 1 && echo @ok",
        1,
    );
    target.stay_gone();
    let mut j = confirmed(&target, &backup);
    j.pause_play_protect = true;
    let mut said = Said::default();
    let report = run_restore(j, &mut |e: &Event| said.note(e)).unwrap();
    assert!(report.stopped.is_some());
    assert_eq!(said.waiting.len(), 1, "{:?}", said.waiting);
    let open = said
        .notices
        .iter()
        .filter(|n| n.contains("Play Protect could not"));
    assert_eq!(open.count(), 1, "{:?}", said.notices);
}
