//! Phone to phone on two fake phones (spec §8.3, §12).

use std::path::Path;
use std::time::Duration;

use crate::Error;
use crate::category::device_id::SSAID_PATH;
use crate::device::STORAGE_ROOT as R;
use crate::engine::{RestoreJob, TransferJob, run_transfer, run_transfer_with_copy};
use crate::fake_phone::FakeDevice;
use crate::format::BackupDir;
use crate::format::verify::verify;
use crate::journal::Journal;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{CAMERA, CHAT, EVERYTHING, app_phone, job, rooted_target};

const MEDIA: &str = "Android/media/com.example.chat/WhatsApp Images/IMG-1.jpg";

/// A rooted old phone with photos, a download, a store app with data, its app media, a
/// Wi-Fi network and its device ID.
fn old_phone() -> FakeDevice {
    let old = app_phone().with_serial("OLD01");
    old.put_file(&format!("{R}/{MEDIA}"), b"whatsapp", 1_600_000_002);
    old
}

fn everything() -> Vec<CategoryId> {
    let mut all = EVERYTHING.to_vec();
    all.push(CategoryId::AppMedia);
    all
}

/// Everything, both phones rooted, every consent given.
fn transfer<'a>(old: &'a FakeDevice, new: &'a FakeDevice, dir: &Path) -> TransferJob<'a> {
    let mut j = TransferJob::new(old, new);
    j.staging = dir.join("staging");
    j.free_space = |_| Ok(u64::MAX);
    let t = &mut j.target;
    t.journal = Journal::new(dir.join(".state"));
    t.reconnect_timeout = Duration::from_millis(10);
    t.only = Some(everything());
    t.confirm_app_data = true;
    t.confirm_device_id = true;
    t.framework_timeout = Duration::from_secs(1);
    t.framework_settle = Duration::ZERO;
    t.wifi_save_timeout = Duration::from_secs(1);
    j
}

fn run(j: TransferJob<'_>) -> (Report, Vec<Event>) {
    let mut events = Vec::new();
    let report = run_transfer(j, &mut |e: &Event| events.push(e.clone())).unwrap();
    (report, events)
}

/// Commands that change a phone. A transfer never sends one to the old phone.
const CHANGES: [&str; 12] = [
    "tar -x",
    "pm install",
    "pm grant",
    "cmd wifi",
    "mv ",
    "chown",
    "chmod",
    "restorecon",
    "stop",
    "start",
    "touch",
    "sh -c mkdir",
];

fn changes(dev: &FakeDevice) -> Vec<String> {
    let log = dev.log().into_iter();
    log.filter(|c| CHANGES.iter().any(|w| c.starts_with(w)))
        .collect()
}

/// Reads of shared storage on the old phone.
fn file_reads(dev: &FakeDevice) -> usize {
    let tar = format!("tar -c -f - -C {R}");
    dev.log().iter().filter(|c| c.starts_with(&tar)).count()
}

#[test]
fn everything_moves_in_the_restore_order() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    let (report, events) = run(transfer(&old, &new, tmp.path()));
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert_eq!(report.job, "transfer");
    assert_eq!(
        report.device,
        "Google Pixel 7 (OLD01) to Google Pixel 7 (NEW01)"
    );
    let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "apps:com.example.chat",
            "permissions:com.example.chat",
            "appdata:com.example.chat",
            "photos:DCIM",
            "files:Download",
            "appmedia:com.example.chat",
            "media-scan",
            "wifi",
            "deviceid"
        ]
    );
    let app = new.app(CHAT).unwrap();
    assert_eq!(
        (app.version_code, app.installer.as_deref()),
        (7, Some("com.android.vending"))
    );
    assert_eq!(app.splits, vec!["config.de".to_string()]);
    assert_eq!(app.granted, vec![CAMERA.to_string()]);
    let hello = format!("/data/data/{CHAT}/files/hello.txt");
    assert_eq!(new.file(&hello).unwrap().0, b"hello");
    assert_eq!(new.owner(&hello), Some((app.uid, app.uid)));
    for (path, data, mtime) in [
        ("DCIM/Camera/a.jpg", &b"jpeg-a"[..], 1_600_000_000),
        (MEDIA, b"whatsapp", 1_600_000_002),
    ] {
        let got = new.file(&format!("{R}/{path}"));
        assert_eq!(got, Some((data.to_vec(), mtime)), "{path}");
    }
    assert_eq!(new.wifi_networks()[0].0, "Home");
    let ssaid = String::from_utf8(new.file(SSAID_PATH).unwrap().0).unwrap();
    let id = format!("name=\"{}\" value=\"abcdef0123456789\"", app.uid);
    assert!(ssaid.contains(&id), "{ssaid}");
    let notices: Vec<&String> = events
        .iter()
        .filter_map(|e| match e {
            Event::Notice { message } => Some(message),
            _ => None,
        })
        .collect();
    let says = |text: &str| notices.iter().any(|n| n.contains(text));
    assert!(says("on the old phone"), "{notices:?}");
    assert!(
        says("Don't use the moved apps on both phones"),
        "{notices:?}"
    );
    assert!(says("does not copy contacts"), "{notices:?}");
}

#[test]
fn the_old_phone_is_only_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    let (report, _) = run(transfer(&old, &new, tmp.path()));
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert_eq!(changes(&old), Vec::<String>::new());
    assert!(!changes(&new).is_empty());
}

#[test]
fn a_second_move_reads_no_file_and_installs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    run(transfer(&old, &new, tmp.path()));
    let reads = file_reads(&old);
    let (again, _) = run(transfer(&old, &new, tmp.path()));
    assert_eq!(again.exit_code(), 0, "{again:#?}");
    assert_eq!(file_reads(&old), reads);
    match &again.items[0].outcome {
        Outcome::Skipped { reason } => {
            assert!(reason.contains("already has version"), "{reason}")
        }
        o => panic!("{o:?}"),
    }
}

/// The old phone is lost while an APK is read, then the new one while a photo is written:
/// each is waited for, and the move ends whole.
#[test]
fn either_phone_may_drop_off_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    old.cut_next_backup_after(700);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Apps, CategoryId::Photos]);
    new.put_file(&format!("{R}/DCIM/Camera/keep.jpg"), b"mine", 1);
    let (report, events) = run(j);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert!(lost(&events, "OLD01"), "{events:#?}");
    assert!(new.app(CHAT).is_some());

    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    new.cut_next_restore_after(600);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let (report, events) = run(j);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert!(lost(&events, "NEW01"), "{events:#?}");
    let got = new.file(&format!("{R}/DCIM/Camera/a.jpg"));
    assert_eq!(got, Some((b"jpeg-a".to_vec(), 1_600_000_000)));
}

fn waits(events: &[Event]) -> Vec<&String> {
    let waits = events.iter().filter_map(|e| match e {
        Event::Waiting { reason } => Some(reason),
        _ => None,
    });
    waits.collect()
}

/// Wi-Fi needs root on the old phone only, and Android 11 on the new one (spec §8.3): a new
/// phone without root is never asked for it.
#[test]
fn wifi_moves_to_a_new_phone_without_root() {
    let tmp = tempfile::tempdir().unwrap();
    let old = old_phone();
    let new = FakeDevice::android(35).with_serial("NEW01");
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Wifi]);
    let (report, events) = run(j);
    assert_eq!(waits(&events), Vec::<&String>::new());
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert_eq!(new.wifi_networks()[0].0, "Home");

    // Everything it can: what needs root on the new phone is left out from the start, the
    // rest moves without a wait.
    let tmp = tempfile::tempdir().unwrap();
    let new = FakeDevice::android(35).with_serial("NEW01");
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = None;
    let (report, events) = run(j);
    assert_eq!(waits(&events), Vec::<&String>::new());
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    let outcome = |item: &str| {
        let found = report.items.iter().find(|i| i.item == item);
        found.map(|i| i.outcome.clone())
    };
    assert!(matches!(outcome("wifi"), Some(Outcome::Done { .. })));
    assert!(matches!(outcome("photos:DCIM"), Some(Outcome::Done { .. })));
    match outcome("appdata") {
        Some(Outcome::Skipped { reason }) => {
            assert!(reason.contains("new phone isn't rooted"), "{reason}")
        }
        o => panic!("{o:?}: {report:#?}"),
    }
    assert_eq!(new.wifi_networks()[0].0, "Home");
}

/// Root that ends on the old phone fails what is read with it; root that ends on the new
/// phone fails only what is written with it.
#[test]
fn root_that_ends_counts_for_its_own_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let old = old_phone();
    let new = FakeDevice::android(35).with_serial("NEW01");
    old.root_ends_after(0);
    old.disconnect_next_stream(1);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos, CategoryId::Wifi]);
    let (report, _) = run(j);
    let wifi = report.items.iter().find(|i| i.item == "wifi").unwrap();
    match &wifi.outcome {
        Outcome::Failed { error } => {
            assert!(
                error.contains("the old phone gives no root access"),
                "{error}"
            )
        }
        o => panic!("{o:?}: {report:#?}"),
    }
}

/// phonehop waited for the phone with this serial.
fn lost(events: &[Event], serial: &str) -> bool {
    let says = format!("connection to phone {serial} was lost");
    let mut waits = events.iter().filter_map(|e| match e {
        Event::Waiting { reason } => Some(reason),
        _ => None,
    });
    waits.any(|reason| reason.contains(&says))
}

/// The new phone went for good in the middle of a photo. The next move between the same
/// phones replaces that photo: it is phonehop's own (the restore log of `transfer|OLD01`).
#[test]
fn a_move_cut_for_good_is_finished_by_the_next() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    old.put_file(
        &format!("{R}/DCIM/Camera/big.jpg"),
        &[9u8; 20_000],
        1_600_000_009,
    );
    new.cut_next_restore_after(12_000);
    new.stay_gone();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let first = run_transfer(j, &mut |_: &Event| {});
    let stopped = match first {
        Ok(r) => r.exit_code() == 1,
        Err(e) => matches!(e, Error::DeviceGone(_)),
    };
    assert!(stopped);
    new.come_back();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let (again, events) = run(j);
    assert_eq!(again.exit_code(), 0, "{again:#?}");
    // There is no backup here that the user could look for.
    let told = events.iter().filter_map(|e| match e {
        Event::Notice { message } if message.contains("cut short") => Some(message),
        _ => None,
    });
    let told: Vec<&String> = told.collect();
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told.iter().all(|n| !n.contains("backup")), "{told:?}");
    assert!(told[1].contains("DCIM/Camera/big.jpg"), "{told:?}");
    let got = new.file(&format!("{R}/DCIM/Camera/big.jpg"));
    assert_eq!(got, Some((vec![9u8; 20_000], 1_600_000_009)));
}

/// Same phone, a busy phone, a full new phone and a full computer: refused before any
/// change.
#[test]
fn what_cannot_work_is_refused_before_anything_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let old = old_phone();
    let same = run_transfer(transfer(&old, &old, tmp.path()), &mut |_: &Event| {});
    let e = same.unwrap_err();
    assert!(matches!(e, Error::Usage(_)), "{e:?}");
    assert!(e.to_string().contains("the same phone"), "{e}");

    let new = rooted_target();
    let journal = Journal::new(tmp.path().join(".state"));
    let held = journal.lock_phone_for_job("OLD01").unwrap();
    let busy = run_transfer(transfer(&old, &new, tmp.path()), &mut |_: &Event| {});
    assert!(busy.unwrap_err().to_string().contains("another phonehop"));
    drop(held);
    assert_eq!(changes(&new), Vec::<String>::new());

    let new = rooted_target();
    new.set_free_kb(1);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos, CategoryId::Files]);
    let full = run_transfer(j, &mut |_: &Event| {});
    assert!(matches!(full, Err(Error::NoSpace { .. })), "{full:?}");
    assert_eq!(changes(&new), Vec::<String>::new());

    let new = rooted_target();
    let mut j = transfer(&old, &new, tmp.path());
    j.free_space = |_| Ok(1024);
    let full = run_transfer(j, &mut |_: &Event| {});
    let e = full.unwrap_err();
    assert!(e.to_string().contains("this computer"), "{e}");
    assert_eq!(changes(&new), Vec::<String>::new());
}

/// What passed through the computer is gone at the end, also after a failed install.
#[test]
fn nothing_readable_stays_on_the_computer() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    new.fail_next(
        "pm install-commit",
        1,
        "Failure [INSTALL_FAILED_INTERNAL_ERROR]",
    );
    let (report, _) = run(transfer(&old, &new, tmp.path()));
    assert_eq!(report.exit_code(), 2, "{report:#?}");
    let staging = tmp.path().join("staging");
    let left: Vec<_> = walk(&staging);
    assert_eq!(left, Vec::<String>::new());
}

fn walk(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for e in read.flatten() {
        let p = e.path();
        if p.is_dir() {
            files.extend(walk(&p));
        } else {
            files.push(p.display().to_string());
        }
    }
    files
}

/// `--keep-copy`: a backup of the old phone, then a restore of it. The backup verifies.
#[test]
fn a_kept_copy_is_a_backup_that_verifies() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    let mut backup = job(&old, tmp.path());
    backup.password = Some(crate::format::Password::new("pw"));
    backup.work_factor = Some(10);
    backup.only = Some(vec![CategoryId::Photos, CategoryId::Apps]);
    let restore = |dir: std::path::PathBuf| {
        let mut j = RestoreJob::new(&new, dir);
        j.password = Some(crate::format::Password::new("pw"));
        j.reconnect_timeout = Duration::from_millis(10);
        j.journal = Journal::new(tmp.path().join(".state"));
        j
    };
    let (dir, reports) =
        run_transfer_with_copy(backup, &new, restore, &mut |_: &Event| {}).unwrap();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|r| r.exit_code() == 0), "{reports:#?}");
    let opened = BackupDir::open(&dir, Some(crate::format::Password::new("pw"))).unwrap();
    assert_eq!(verify(&opened).unwrap().exit_code(), 0);
    assert!(new.app(CHAT).is_some());
}
