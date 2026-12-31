//! Phone to phone on two fake phones.

use std::path::Path;
use std::time::Duration;

use crate::Error;
use crate::category::device_id::SSAID_PATH;
use crate::category::shared_storage::{Conflict, new_path};
use crate::device::{Device, STORAGE_ROOT as R};
use crate::engine::{
    RestoreJob, TransferJob, plan_transfer, run_transfer, run_transfer_with_copy, wait_for_phones,
};
use crate::fake_phone::{FakeApp, FakeDevice};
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
    t.confirm_app_data = Some(true);
    t.confirm_device_id = Some(true);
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
const CHANGES: [&str; 16] = [
    "tar -x",
    "rm ",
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
    "appops set",
    "content insert",
    "content delete",
];

/// phonehop's helper is a temporary file: taking it away again changes nothing of the user's.
const HELPER_GOES: &str = "rm -rf /data/local/tmp/phonehop";

fn changes(dev: &FakeDevice) -> Vec<String> {
    let log = dev.log().into_iter().filter(|c| c != HELPER_GOES);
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
    assert!(says("does not copy RCS chats"), "{notices:?}");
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

/// Wi-Fi needs root on the old phone only, and Android 11 on the new one: a new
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

/// An old phone with three photos in DCIM/Camera.
fn photo_phone(sdk: u32) -> FakeDevice {
    let old = FakeDevice::android(sdk).with_serial("OLD01");
    old.put_file(&format!("{R}/{A}"), b"jpeg-a", 1_600_000_000);
    old.put_file(&format!("{R}/{B}"), &[1u8; 100], 1_600_000_001);
    old.put_file(&format!("{R}/{C}"), &[7u8; 4000], 1_600_000_002);
    old
}

const A: &str = "DCIM/Camera/a.jpg";
const B: &str = "DCIM/Camera/b.jpg";
const C: &str = "DCIM/Camera/c.jpg";

/// The new phone has its own, different a.jpg (from a cloud backup, say). It keeps it, so the
/// old phone's a.jpg is not read, in this move or in any later one; the report still says it
/// was kept.
#[test]
fn a_file_the_new_phone_keeps_is_never_read() {
    let tmp = tempfile::tempdir().unwrap();
    let old = photo_phone(34);
    let new = FakeDevice::android(35).with_serial("NEW01");
    new.put_file(&format!("{R}/{A}"), b"mine", 5);
    for run_no in 1..=2 {
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Photos]);
        let (report, _) = run(j);
        assert_eq!(report.exit_code(), 0, "{report:#?}");
        let dcim = item(&report, "photos:DCIM");
        let moved = if run_no == 1 { 2 } else { 0 };
        let want = format!(
            "{moved} files moved (0.0 MB), {} already there, 1 kept the phone's own version",
            2 - moved
        );
        assert_eq!(
            dcim.outcome,
            Outcome::Done { detail: want },
            "move {run_no}"
        );
        let kept = "kept the phone's own DCIM/Camera/a.jpg (4 bytes; the old phone's is 6 bytes)";
        assert_eq!(dcim.warnings, [kept], "move {run_no}");
    }
    let reads: Vec<String> = old
        .log()
        .into_iter()
        .filter(|c| c.starts_with("tar -c") && c.contains("a.jpg"))
        .collect();
    assert_eq!(reads, Vec::<String>::new());
    assert_eq!(old.bytes_read(), 4_100, "b.jpg and c.jpg, once");
    assert_eq!(new.file(&format!("{R}/{A}")).unwrap().0, b"mine");
}

/// A new phone. With a photo of its own in DCIM, only the files it lacks are named to the
/// old phone's tar; without, one tar sends the whole folder.
fn new_phone(one_stream: bool) -> FakeDevice {
    let new = FakeDevice::android(35).with_serial("NEW01");
    if !one_stream {
        new.put_file(&format!("{R}/DCIM/mine.jpg"), b"mine", 1);
    }
    new
}

fn photos(old: &FakeDevice, new: &FakeDevice, dir: &Path) -> (Report, Vec<Event>) {
    let mut j = transfer(old, new, dir);
    j.target.only = Some(vec![CategoryId::Photos]);
    run(j)
}

fn item<'r>(report: &'r Report, name: &str) -> &'r crate::model::report::ItemReport {
    let found = report.items.iter().find(|i| i.item == name);
    found.unwrap_or_else(|| panic!("no {name}: {report:#?}"))
}

/// a.jpg and c.jpg arrived whole, b.jpg is not on the new phone, and the report says so.
fn only_b_stayed_behind(old: &FakeDevice, new: &FakeDevice, report: &Report, why: &str) {
    let dcim = item(report, "photos:DCIM");
    assert!(
        matches!(dcim.outcome, Outcome::Done { .. }),
        "{}: {report:#?}",
        old.info().sdk
    );
    let says = format!("{why} {B}, so it was not moved");
    assert!(
        dcim.warnings.iter().any(|w| w == &says),
        "{}: {:#?}",
        old.info().sdk,
        dcim.warnings
    );
    assert_eq!(new.file(&format!("{R}/{B}")), None, "{}", old.info().sdk);
    for (path, data, mtime) in [
        (A, b"jpeg-a".to_vec(), 1_600_000_000),
        (C, vec![7u8; 4000], 1_600_000_002),
    ] {
        let got = new.file(&format!("{R}/{path}"));
        assert_eq!(got, Some((data, mtime)), "{}: {path}", old.info().sdk);
    }
}

/// A file the old phone cannot open (Android 11 and later send nothing for it) is not
/// moved, and the report names it: otherwise the user wipes the old phone with it on.
#[test]
fn a_file_the_old_phone_cannot_open_is_named() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let old = photo_phone(30);
        old.tar_cannot_open(&format!("{R}/{B}"));
        let new = new_phone(one_stream);
        let (report, _) = photos(&old, &new, tmp.path());
        only_b_stayed_behind(&old, &new, &report, "the old phone could not open");
    }
}

/// Its name has two lines, so what tar says cannot be told apart. The report has all of it, on
/// one line.
#[test]
fn what_the_old_phones_tar_says_is_one_line() {
    let tmp = tempfile::tempdir().unwrap();
    let old = photo_phone(30);
    old.put_file(&format!("{R}/DCIM/c\nd.jpg"), b"x", 1);
    old.tar_cannot_open(&format!("{R}/DCIM/c\nd.jpg"));
    let (report, _) = photos(&old, &new_phone(true), tmp.path());
    let mut warnings = report.items.iter().flat_map(|i| &i.warnings);
    let said = warnings.find(|w| w.contains("could not be read on the old phone"));
    let said = said.unwrap_or_else(|| panic!("{report:?}"));
    assert!(said.contains("c d.jpg") && !said.contains('\n'), "{said:?}");
}

/// Android 9 and 10: tar sends a file's header, then cannot open the file, and what comes
/// next (the next file) would be taken for its data. Nothing of it stays on the new phone,
/// the rest of the folder still comes, and the next move does the same, not "already there".
#[test]
fn a_file_android_10_cannot_open_never_arrives_as_other_data() {
    for sdk in [28, 29] {
        for one_stream in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let old = photo_phone(sdk);
            old.tar_cannot_open(&format!("{R}/{B}"));
            let new = new_phone(one_stream);
            let (first, _) = photos(&old, &new, tmp.path());
            only_b_stayed_behind(&old, &new, &first, "the old phone could not open");
            let (again, _) = photos(&old, &new, tmp.path());
            only_b_stayed_behind(&old, &new, &again, "the old phone could not open");
        }
    }
}

/// The new phone goes for good before phonehop could delete what came in place of b.jpg (as
/// when phonehop is killed then): the next move takes it away, although it has b.jpg's size
/// and date.
#[test]
fn what_came_in_place_of_an_unopened_file_goes_with_the_next_move() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let old = photo_phone(29);
        old.tar_cannot_open(&format!("{R}/{B}"));
        let new = new_phone(one_stream);
        new.disconnect_on(&format!("rm -f {R}/{B}; echo @end $?"), 1);
        new.stay_gone();
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Photos]);
        let first = run_transfer(j, &mut |_: &Event| {});
        assert!(first.is_ok_and(|r| r.exit_code() != 0), "{one_stream}");
        let left = new
            .file(&format!("{R}/{B}"))
            .map(|(data, mtime)| (data.len(), mtime));
        assert_eq!(left, Some((100, 1_600_000_001)), "{one_stream}");
        new.come_back();
        let (again, _) = photos(&old, &new, tmp.path());
        only_b_stayed_behind(&old, &new, &again, "the old phone could not open");
    }
}

/// The new phone is lost when phonehop deletes what came in place of b.jpg, and comes back:
/// the next try deletes it first.
#[test]
fn what_came_in_place_of_an_unopened_file_goes_after_a_lost_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let old = photo_phone(29);
    old.tar_cannot_open(&format!("{R}/{B}"));
    let new = new_phone(false);
    new.disconnect_on(&format!("rm -f {R}/{B}; echo @end $?"), 1);
    let (report, events) = photos(&old, &new, tmp.path());
    assert!(lost(&events, "NEW01"), "{events:#?}");
    only_b_stayed_behind(&old, &new, &report, "the old phone could not open");
}

/// What comes in place of b.jpg's data on Android 9 and 10, when tar cannot open it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    /// The start of the next file: the archive cannot be read from there on.
    Break,
    /// All that is left, and it is less than b.jpg has.
    End,
    /// A whole entry, that of an empty file: the archive can be read to its end.
    InSync,
}

/// An Android 9 or 10 phone that cannot open b.jpg, the second of its files.
fn cannot_open_b(sdk: u32, after: After) -> FakeDevice {
    let old = photo_phone(sdk);
    match after {
        After::Break => {}
        After::End => old.put_file(&format!("{R}/{B}"), &[1u8; 50_000], 1_600_000_001),
        After::InSync => old.put_file(&format!("{R}/DCIM/Camera/b2.nomedia"), b"", 1_600_000_005),
    }
    old.tar_cannot_open(&format!("{R}/{B}"));
    old
}

/// Whatever comes in place of b.jpg's data: it does not stay on the new phone, and the rest
/// of the folder still moves.
#[test]
fn an_unopened_file_of_any_size_leaves_nothing_in_its_place() {
    for after in [After::Break, After::End, After::InSync] {
        for one_stream in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let (old, new) = (cannot_open_b(29, after), new_phone(one_stream));
            for _ in 0..2 {
                let (report, _) = photos(&old, &new, tmp.path());
                eprintln!("{after:?}, one stream {one_stream}");
                only_b_stayed_behind(&old, &new, &report, "the old phone could not open");
            }
        }
    }
}

/// An archive that broke is given up at once: reading the rest of the folder would show no
/// progress and not see a stop. The rest is read by name.
#[test]
fn a_move_gives_up_an_archive_that_broke() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (cannot_open_b(29, After::Break), new_phone(one_stream));
        let (report, _) = photos(&old, &new, tmp.path());
        only_b_stayed_behind(&old, &new, &report, "the old phone could not open");
        assert_eq!(old.abandoned().len(), 1, "{one_stream}");
    }
}

/// phonehop is killed when the bytes that came in place of b.jpg are on the new phone, with
/// b.jpg's size and date, and before it learns what tar said: the next move does not call
/// that file "already there".
#[test]
fn what_came_in_place_of_an_unopened_file_goes_after_a_kill() {
    for sdk in [28, 29] {
        // Not `InSync`: there only tar's message tells.
        for after in [After::Break, After::End] {
            for one_stream in [true, false] {
                let tmp = tempfile::tempdir().unwrap();
                let (old, new) = (cannot_open_b(sdk, after), new_phone(one_stream));
                old.kill_phonehop_at_the_next_tar_end();
                let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    photos(&old, &new, tmp.path())
                }));
                assert!(killed.is_err(), "{after:?}, one stream {one_stream}");
                let (again, _) = photos(&old, &new, tmp.path());
                eprintln!("{after:?}, one stream {one_stream}");
                only_b_stayed_behind(&old, &new, &again, "the old phone could not open");
            }
        }
    }
}

/// The old phone is lost when its `tar -c` ends, so what tar said is lost, too. The same move
/// does not end with other bytes in b.jpg on the new phone, and the next one says the same.
#[test]
fn what_came_in_place_of_an_unopened_file_goes_when_the_old_phone_was_lost() {
    for after in [After::Break, After::End, After::InSync] {
        for one_stream in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let (old, new) = (cannot_open_b(29, after), new_phone(one_stream));
            old.cut_next_backup_after(usize::MAX);
            let (first, events) = photos(&old, &new, tmp.path());
            assert!(lost(&events, "OLD01"), "{events:#?}");
            eprintln!("{after:?}, one stream {one_stream}");
            only_b_stayed_behind(&old, &new, &first, "the old phone could not open");
            let (again, _) = photos(&old, &new, tmp.path());
            only_b_stayed_behind(&old, &new, &again, "the old phone could not open");
        }
    }
}

/// What came in place of y.jpg is on the new phone since the first try, whose end was lost. In
/// the second one the archive breaks before y.jpg comes again, and tar names it all the same:
/// it goes, and only the files that moved are counted.
#[test]
fn a_file_tar_names_now_goes_although_an_earlier_try_sent_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (photo_phone(29), new_phone(false));
    let y = format!("{R}/DCIM/Camera/y.jpg");
    old.put_file(&y, &[3u8; 100], 1_600_000_006);
    old.put_file(&format!("{y}.nomedia"), b"", 1_600_000_007);
    old.tar_cannot_open(&y);
    old.cut_next_backup_after(usize::MAX);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let mut came = None;
    let report = run_transfer(j, &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            came = new.file(&y).map(|(data, mtime)| (data.len(), mtime));
            old.tar_cannot_open(&format!("{R}/{B}"));
        }
    });
    let report = report.unwrap();
    assert_eq!(came, Some((100, 1_600_000_006)), "the first try sent it");
    only_b_stayed_behind(&old, &new, &report, "the old phone could not open");
    assert_eq!(new.file(&y), None);
    match &item(&report, "photos:DCIM").outcome {
        Outcome::Done { detail } => assert!(detail.starts_with("3 files moved"), "{detail}"),
        o => panic!("{o:?}"),
    }
}

/// adb is killed before what tar said arrives: the file after which the archive broke is not
/// taken for whole, and the report names it.
#[test]
fn a_file_that_broke_the_archive_is_named_without_tars_word() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (cannot_open_b(29, After::Break), new_phone(one_stream));
        old.a_killed_adb_is_silent();
        let (report, _) = photos(&old, &new, tmp.path());
        let dcim = item(&report, "photos:DCIM");
        assert!(matches!(dcim.outcome, Outcome::Done { .. }), "{report:#?}");
        let says = format!("the old phone did not send {B} whole, so it was not moved");
        assert_eq!(dcim.warnings, [says], "{one_stream}");
        assert_eq!(new.file(&format!("{R}/{B}")), None, "{one_stream}");
        let c = new.file(&format!("{R}/{C}"));
        assert_eq!(c, Some((vec![7u8; 4000], 1_600_000_002)), "{one_stream}");
    }
}

/// The archive breaks after a b.jpg that was not sent, as the new phone keeps its own: the
/// file sent before it is whole, and stays.
#[test]
fn a_file_before_the_one_that_broke_the_archive_stays() {
    for silent in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (cannot_open_b(29, After::Break), new_phone(false));
        new.put_file(&format!("{R}/{B}"), b"its own", 7);
        if silent {
            old.a_killed_adb_is_silent();
        }
        let (report, _) = photos(&old, &new, tmp.path());
        let dcim = item(&report, "photos:DCIM");
        assert!(matches!(dcim.outcome, Outcome::Done { .. }), "{report:#?}");
        let about_a = dcim.warnings.iter().any(|w| w.contains(A));
        assert!(!about_a, "{:#?}", dcim.warnings);
        for (path, data, mtime) in [
            (A, b"jpeg-a".to_vec(), 1_600_000_000),
            (B, b"its own".to_vec(), 7),
            (C, vec![7u8; 4000], 1_600_000_002),
        ] {
            let got = new.file(&format!("{R}/{path}"));
            assert_eq!(got, Some((data, mtime)), "{silent}: {path}");
        }
    }
}

/// The new phone's tar gives up after a file that the old phone could not open: that is no
/// reason to read the old phone again, since nothing more can be written.
#[test]
fn a_new_phone_that_takes_no_more_is_not_sent_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (cannot_open_b(29, After::InSync), new_phone(false));
    let big = format!("{R}/DCIM/Camera/big.mp4");
    old.put_file(&big, &[9u8; 200_000], 1_600_000_009);
    old.put_file(&format!("{R}/DCIM/z.jpg"), b"z", 1_600_000_010);
    new.end_next_restore_after(50_000, 1);
    let (report, _) = photos(&old, &new, tmp.path());
    let dcim = item(&report, "photos:DCIM");
    assert!(
        matches!(dcim.outcome, Outcome::Failed { .. }),
        "{report:#?}"
    );
    assert_eq!(file_reads(&old), 1, "{:#?}", old.log());
}

/// The old phone is lost after a.jpg, b.jpg and c.jpg arrived whole, comes back, and then
/// restarts while they are read again: tar cannot open any of them, which says nothing about
/// what the new phone has.
#[test]
fn a_phone_that_restarts_takes_nothing_back() {
    for sdk in [29, 30] {
        let tmp = tempfile::tempdir().unwrap();
        let old = photo_phone(sdk);
        old.put_file(
            &format!("{R}/DCIM/Camera/d.mp4"),
            &[4u8; 90_000],
            1_600_000_003,
        );
        let new = new_phone(false);
        old.cut_next_backup_after(40_000);
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Photos]);
        let (mut waited, mut back) = (0, 0);
        let report = run_transfer(j, &mut |e: &Event| match e {
            Event::Waiting { .. } => {
                waited += 1;
                old.unlock();
            }
            Event::Notice { message } if message.contains("phone is back") => {
                back += 1;
                if back == 1 {
                    old.restarts_in_the_next_backup(1);
                }
            }
            _ => {}
        });
        let report = report.unwrap();
        assert!(waited >= 2, "{sdk}: {report:#?}");
        assert_eq!(report.exit_code(), 0, "{sdk}: {report:#?}");
        let deleted = new.log().into_iter().filter(|c| c.starts_with("rm "));
        let deleted: Vec<String> = deleted.collect();
        assert!(
            deleted.iter().all(|c| !c.contains("c.jpg")),
            "{sdk}: {deleted:?}"
        );
        if sdk >= 30 {
            assert_eq!(deleted, Vec::<String>::new());
        }
        let c = new.file(&format!("{R}/{C}"));
        assert_eq!(c, Some((vec![7u8; 4000], 1_600_000_002)), "{sdk}");
    }
}

/// Android 11 and later send nothing for a file they cannot open: what an earlier try of the
/// same move sent of it is whole, and stays.
#[test]
fn a_file_that_android_11_sent_before_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (photo_phone(30), new_phone(false));
    old.put_file(
        &format!("{R}/DCIM/Camera/d.mp4"),
        &[4u8; 90_000],
        1_600_000_003,
    );
    old.cut_next_backup_after(40_000);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let report = run_transfer(j, &mut |e: &Event| {
        if matches!(e, Event::Waiting { .. }) {
            old.tar_cannot_open(&format!("{R}/{B}"));
        }
    });
    assert_eq!(report.unwrap().exit_code(), 0);
    let b = new.file(&format!("{R}/{B}"));
    assert_eq!(b, Some((vec![1u8; 100], 1_600_000_001)));
}

/// Moves the photos and replaces what the new phone has.
fn photos_over(old: &FakeDevice, new: &FakeDevice, dir: &Path) -> Report {
    let mut j = transfer(old, new, dir);
    j.target.only = Some(vec![CategoryId::Photos]);
    j.target.conflict = Conflict::Overwrite;
    run(j).0
}

/// `--overwrite` replaces the new phone's own files, but not one whose replacement cannot
/// come: on Android 9 and 10 it would be gone before the old phone says so.
#[test]
fn overwrite_keeps_a_file_whose_replacement_cannot_come() {
    for sdk in [28, 29, 30] {
        for after in [After::Break, After::End, After::InSync] {
            let tmp = tempfile::tempdir().unwrap();
            let (old, new) = (cannot_open_b(sdk, after), new_phone(false));
            new.put_file(&format!("{R}/{A}"), b"another a", 5);
            new.put_file(&format!("{R}/{B}"), b"its own", 7);
            for _ in 0..2 {
                let report = photos_over(&old, &new, tmp.path());
                let dcim = item(&report, "photos:DCIM");
                let says = format!(
                    "the old phone could not open {B}, so it was not moved, and the new phone keeps its own version"
                );
                assert_eq!(dcim.warnings, [says], "{sdk} {after:?}");
                match &dcim.outcome {
                    Outcome::Done { detail } => {
                        assert!(detail.contains("1 kept the phone's own"), "{detail}")
                    }
                    o => panic!("{o:?}"),
                }
                for (path, data, mtime) in [
                    (A, b"jpeg-a".to_vec(), 1_600_000_000),
                    (B, b"its own".to_vec(), 7),
                    (C, vec![7u8; 4000], 1_600_000_002),
                ] {
                    let got = new.file(&format!("{R}/{path}"));
                    assert_eq!(got, Some((data, mtime)), "{sdk} {after:?}: {path}");
                }
            }
        }
    }
}

/// The old phone could still open b.jpg when it was asked, and then not: what the new phone
/// had is replaced by then, and the report does not hide it.
#[test]
fn overwrite_says_when_the_new_phones_own_file_is_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (cannot_open_b(29, After::Break), new_phone(false));
    new.put_file(&format!("{R}/{B}"), b"its own", 7);
    old.answer_next("sh -c 'cd ", 0, "yes\n", "");
    let report = photos_over(&old, &new, tmp.path());
    let dcim = item(&report, "photos:DCIM");
    let says = format!(
        "the old phone could not open {B}, so it was not moved, and the new phone's own version of it is lost"
    );
    assert_eq!(dcim.warnings, [says], "{report:#?}");
    assert_eq!(new.file(&format!("{R}/{B}")), None);
}

/// What an earlier move left in place of b.jpg is not the new phone's own: `--overwrite` does
/// not keep it.
#[test]
fn overwrite_does_not_keep_what_an_earlier_move_left() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (cannot_open_b(29, After::Break), new_phone(false));
    new.disconnect_on(&format!("rm -f {R}/{B}; echo @end $?"), 1);
    new.stay_gone();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let first = run_transfer(j, &mut |_: &Event| {});
    assert!(first.is_ok_and(|r| r.exit_code() != 0));
    assert!(new.exists(&format!("{R}/{B}")));
    new.come_back();
    let report = photos_over(&old, &new, tmp.path());
    only_b_stayed_behind(&old, &new, &report, "the old phone could not open");
}

/// Only files that would replace one of the new phone are asked for first, and only on a
/// phone whose tar sends a file's header before it opens the file.
#[test]
fn only_what_would_be_replaced_is_opened_first() {
    let asked = |sdk: u32, own: &[&str], conflict: Conflict| {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (photo_phone(sdk), new_phone(false));
        for path in own {
            new.put_file(&format!("{R}/{path}"), b"its own", 7);
        }
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Photos]);
        j.target.conflict = conflict;
        assert_eq!(run(j).0.exit_code(), 0);
        let log = old
            .log()
            .into_iter()
            .filter(|c| c.starts_with("sh -c 'cd "));
        log.collect::<Vec<_>>()
    };
    assert!(asked(30, &[B], Conflict::Overwrite).is_empty());
    assert!(asked(29, &[], Conflict::Overwrite).is_empty());
    assert!(asked(29, &[B], Conflict::KeepPhone).is_empty());
    let asked = asked(29, &[B], Conflict::Overwrite);
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains(B) && !asked[0].contains(A), "{asked:?}");
}

/// Files that went away on the old phone since it was listed are not moved: the report
/// says so, and the folder is not failed for it, also when that file is all a batch names.
#[test]
fn a_file_gone_from_the_old_phone_since_the_listing_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let old = photo_phone(30);
    let new = new_phone(false);
    new.put_file(&format!("{R}/{A}"), b"jpeg-a", 1_600_000_000);
    new.put_file(&format!("{R}/{C}"), &[7u8; 4000], 1_600_000_002);
    old.vanishes_after_listing(&format!("{R}/{B}"));
    let (report, _) = photos(&old, &new, tmp.path());
    let dcim = item(&report, "photos:DCIM");
    assert!(matches!(dcim.outcome, Outcome::Done { .. }), "{report:#?}");
    let says = format!("{B} was not moved: it is no longer on the old phone");
    assert!(dcim.warnings.contains(&says), "{:#?}", dcim.warnings);
}

/// A name that is not valid text comes from the phone's listing changed, so tar cannot be
/// given it: the report says so in both ways of reading a folder.
#[test]
fn a_name_that_is_no_text_is_named_in_both_ways_of_reading() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let old = photo_phone(30);
        old.name_is_no_text(&format!("{R}/{B}"), b"b\xff.jpg");
        let new = new_phone(one_stream);
        let (report, _) = photos(&old, &new, tmp.path());
        let dcim = item(&report, "photos:DCIM");
        assert!(matches!(dcim.outcome, Outcome::Done { .. }), "{report:#?}");
        let says = "skipped DCIM/Camera/b\u{FFFD}.jpg: its name is not valid text";
        assert!(
            dcim.warnings.iter().any(|w| w == says),
            "{one_stream}: {:#?}",
            dcim.warnings
        );
        let got = new.file(&format!("{R}/{C}"));
        assert_eq!(got, Some((vec![7u8; 4000], 1_600_000_002)), "{one_stream}");
    }
}

/// A name with a line break moves whole when only some files are named, too. This new phone
/// refuses it: the old phone is asked for the old name, and the new one gets another.
#[test]
fn a_name_with_a_line_break_moves_in_both_ways_of_reading() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let old = photo_phone(30);
        let odd = "DCIM/Camera/two\nlines.jpg";
        old.put_file(&format!("{R}/{odd}"), b"odd", 1_600_000_003);
        // Where the first half of the name would point.
        old.put_file(&format!("{R}/DCIM/Camera/two"), b"two", 1_600_000_004);
        let new = new_phone(one_stream);
        let (report, _) = photos(&old, &new, tmp.path());
        let dcim = item(&report, "photos:DCIM");
        assert!(matches!(dcim.outcome, Outcome::Done { .. }), "{report:#?}");
        let there = "DCIM/Camera/two_lines-4DD8B5E9.jpg";
        assert_eq!(dcim.warnings, [is_now(odd, there)], "{one_stream}");
        let got = new.file(&format!("{R}/{there}"));
        assert_eq!(got, Some((b"odd".to_vec(), 1_600_000_003)), "{one_stream}");
        let reads = old.log().into_iter().filter(|c| c.starts_with("tar -c"));
        let reads: Vec<String> = reads.collect();
        assert_eq!(reads.len(), 1, "{one_stream}: {reads:#?}");
    }
}

/// The report about a name that the new phone refuses.
fn is_now(old: &str, new: &str) -> String {
    format!("{old} is now {new}: Android 11 and later refuse its old name")
}

/// Names that the new phone refuses: the next move finds the files under their new ones, and
/// reads nothing again.
#[test]
fn a_second_move_finds_the_files_with_new_names() {
    for one_stream in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let old = photo_phone(29);
        let names = ["10:30.jpg", "10?30.jpg", "10_30.jpg", "Trip: Rome/a.jpg"];
        for name in names {
            let data = name.as_bytes();
            old.put_file(&format!("{R}/DCIM/{name}"), data, 1_600_000_003);
        }
        let new = new_phone(one_stream);
        let (first, _) = photos(&old, &new, tmp.path());
        let first = item(&first, "photos:DCIM");
        assert_eq!(first.warnings.len(), 3, "{first:#?}");
        let has = new.paths_under(&format!("{R}/DCIM"));
        let files = has.iter().filter_map(|path| new.file(path));
        let data: Vec<Vec<u8>> = files.map(|(data, _)| data).collect();
        for name in names {
            let found = data.iter().filter(|data| *data == name.as_bytes());
            assert_eq!(found.count(), 1, "{one_stream}: {name}: {has:#?}");
        }
        let read = old.bytes_read();
        let (again, _) = photos(&old, &new, tmp.path());
        let again = item(&again, "photos:DCIM");
        let Outcome::Done { detail } = &again.outcome else {
            panic!("{again:#?}");
        };
        assert!(
            detail.starts_with("0 files moved (0.0 MB), 7 already"),
            "{detail}"
        );
        let sorted = |item: &crate::model::report::ItemReport| {
            let mut warnings = item.warnings.clone();
            warnings.sort();
            warnings
        };
        assert_eq!(sorted(again), sorted(first), "{one_stream}");
        assert_eq!(new.paths_under(&format!("{R}/DCIM")), has, "{one_stream}");
        assert_eq!(old.bytes_read(), read, "{one_stream}");
    }
}

/// The new phone has a part of a folder at the top of the storage under its new name: only files
/// are asked for, not the whole folder.
#[test]
fn a_top_folder_that_is_there_under_its_new_name_is_not_read_whole() {
    let folder = "Trip: Rome";
    let there = new_path(folder, 35).unwrap();
    for (has_some, asks) in [(false, "'./Trip: Rome'"), (true, "'./Trip: Rome/a.txt'")] {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(30).with_serial("OLD01");
        old.put_file(&format!("{R}/{folder}/a.txt"), b"a", 1_600_000_000);
        let new = FakeDevice::android(35).with_serial("NEW01");
        if has_some {
            new.put_file(&format!("{R}/{there}/mine.txt"), b"mine", 1);
        }
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Files]);
        let (report, _) = run(j);
        let got = new.file(&format!("{R}/{there}/a.txt"));
        assert_eq!(got, Some((b"a".to_vec(), 1_600_000_000)), "{report:#?}");
        let reads = old.log().into_iter().filter(|c| c.starts_with("tar -c"));
        let reads: Vec<String> = reads.collect();
        assert!(matches!(&reads[..], [r] if r.ends_with(asks)), "{reads:#?}");
    }
}

/// Two files of the old phone that get one name on the new one: the first stays there, also
/// when a later move replaces what differs.
#[test]
fn of_two_files_that_get_one_name_the_first_stays_in_every_move() {
    let first = "DCIM/Camera/a:b.jpg";
    let second = new_path(first, 35).unwrap();
    for one_stream in [true, false] {
        for over in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let old = photo_phone(30);
            old.put_file(&format!("{R}/{first}"), b"first", 1_600_000_003);
            old.put_file(&format!("{R}/{second}"), b"the second", 1_500_000_000);
            let new = new_phone(one_stream);
            for run_no in 1..=3 {
                let report = match over {
                    true => photos_over(&old, &new, tmp.path()),
                    false => photos(&old, &new, tmp.path()).0,
                };
                let has = new.file(&format!("{R}/{second}")).unwrap();
                let case = format!("one stream {one_stream}, over {over}, run {run_no}");
                assert_eq!(has, (b"first".to_vec(), 1_600_000_003), "{case}");
                let why = format!(
                    "skipped {second}: on the new phone it would have the same name as {first}, \
                     which the old phone has, too"
                );
                let warnings = &item(&report, "photos:DCIM").warnings;
                assert_eq!(*warnings, [why, is_now(first, &second)], "{case}");
            }
        }
    }
}

/// Android 10 cannot open a file whose name the new phone refuses: what came in its place is
/// taken away under the new name, and the report names the old one.
#[test]
fn an_unopened_file_with_a_new_name_leaves_nothing_in_its_place() {
    for name in ["DCIM/Camera/b:2.jpg", "DCIM/Camera/b\n2.jpg"] {
        for one_stream in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let old = photo_phone(29);
            old.put_file(&format!("{R}/{name}"), &[2u8; 100], 1_600_000_009);
            old.tar_cannot_open(&format!("{R}/{name}"));
            let new = new_phone(one_stream);
            for _ in 0..2 {
                let (report, _) = photos(&old, &new, tmp.path());
                let dcim = item(&report, "photos:DCIM");
                let says = format!("the old phone could not open {name}, so it was not moved");
                assert_eq!(dcim.warnings, [says], "{one_stream}: {report:#?}");
                let has = new.paths_under(&format!("{R}/DCIM/Camera"));
                let want = ["", "/a.jpg", "/b.jpg", "/c.jpg"];
                let want = want.map(|name| format!("{R}/DCIM/Camera{name}"));
                assert_eq!(has, want, "{one_stream}");
            }
        }
    }
}

/// The new phone has another version under the old name, from before its update. That one is
/// not touched when the old phone's cannot be opened, also with `Overwrite`.
#[test]
fn an_unopened_file_with_a_new_name_leaves_the_old_one_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let old = photo_phone(29);
    let name = "DCIM/Camera/b:2.jpg";
    old.put_file(&format!("{R}/{name}"), &[2u8; 100], 1_600_000_009);
    old.tar_cannot_open(&format!("{R}/{name}"));
    let new = new_phone(false);
    new.put_file(&format!("{R}/{name}"), b"its own", 7);
    let report = photos_over(&old, &new, tmp.path());
    let says = format!(
        "the old phone could not open {name}, so it was not moved, and the new phone keeps its own version"
    );
    assert_eq!(item(&report, "photos:DCIM").warnings, [says]);
    let got = new.file(&format!("{R}/{name}"));
    assert_eq!(got, Some((b"its own".to_vec(), 7)));
    let has = new.paths_under(&format!("{R}/DCIM/Camera"));
    assert_eq!(has.len(), 5, "{has:#?}");
}

/// The same with the new phone's own version under the new name: the report says that it stays.
#[test]
fn an_unopened_file_leaves_the_one_under_its_new_name_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let old = photo_phone(29);
    let name = "DCIM/Camera/b:2.jpg";
    old.put_file(&format!("{R}/{name}"), &[2u8; 100], 1_600_000_009);
    old.tar_cannot_open(&format!("{R}/{name}"));
    let new = new_phone(false);
    let there = format!("{R}/{}", new_path(name, 35).unwrap());
    new.put_file(&there, b"its own", 7);
    let report = photos_over(&old, &new, tmp.path());
    let says = format!(
        "the old phone could not open {name}, so it was not moved, and the new phone keeps its own version"
    );
    assert_eq!(item(&report, "photos:DCIM").warnings, [says]);
    assert_eq!(new.file(&there), Some((b"its own".to_vec(), 7)));
}

/// A batch of names fits the command line as it is sent, quoted: Windows takes 32,767
/// characters for adb and all it is given.
#[test]
fn a_batch_of_names_counts_them_as_they_are_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(30).with_serial("OLD01");
    let quotes = "'".repeat(100);
    for i in 0..250 {
        old.put_file(&format!("{R}/DCIM/{quotes}{i}.jpg"), b"q", 1_600_000_000);
    }
    let new = new_phone(false);
    let (report, _) = photos(&old, &new, tmp.path());
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    let reads: Vec<usize> = old
        .log()
        .iter()
        .filter(|c| c.starts_with("tar -c"))
        .map(|c| c.len())
        .collect();
    assert!(reads.len() > 1, "{reads:?}");
    assert!(reads.iter().all(|n| *n <= 24_100), "{reads:?}");
    let moved = new.file(&format!("{R}/DCIM/{quotes}249.jpg"));
    assert_eq!(moved, Some((b"q".to_vec(), 1_600_000_000)));
}

/// What a crash left in the temporary folder of the old phone goes as soon as both phones
/// are locked, also when the move then has nothing to do.
#[test]
fn a_crash_leftover_goes_before_the_move_plans() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(34).with_serial("OLD01");
    let new = new_phone(true);
    let left = tmp.path().join("staging/OLD01");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("part"), b"encrypted").unwrap();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let nothing = run_transfer(j, &mut |_: &Event| {});
    assert!(nothing.is_err(), "{nothing:#?}");
    assert!(!left.exists());
}

/// Each phone has its own temporary folder, named as its lock is: two moves at once never
/// share one.
#[test]
fn the_temporary_folder_is_named_as_the_phone_lock() {
    let dir = Path::new("staging");
    let folder = |serial: &str| crate::engine::transfer::staging_folder(dir, serial);
    assert_ne!(folder("a.b"), folder("a-b"));
    assert_eq!(folder("192.168.1.5:5555"), dir.join("192.168.1.5_5555"));
    assert_eq!(folder("R5CT-1_x"), dir.join("R5CT-1_x"));
}

/// Every text of a job, as `--json` shows it.
fn texts(events: &[Event]) -> String {
    serde_json::to_string(events).unwrap()
}

/// The restore steps that a move shares name the old phone, never a backup: there is none
/// the user could look for or restore again.
#[test]
fn a_move_names_the_old_phone_and_no_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let old = old_phone();
    old.put_file(&format!("{R}/Download/d/f.txt"), b"f", 1_600_000_003);
    old.put_file(&format!("{R}/Download/x"), b"x", 1_600_000_004);
    let new = rooted_target();
    // Another signer: the install fails, and the older app stays.
    new.install_app(FakeApp::new(CHAT, 5).signed_by("someone-else"));
    new.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
    new.put_file(&format!("{R}/Download/d"), b"mine", 1);
    new.put_file(&format!("{R}/Download/x/mine.txt"), b"mine", 1);
    let (report, events) = run(transfer(&old, &new, tmp.path()));
    let all = texts(&events);
    for wrong in [
        "the backup",
        "this backup",
        "restore again",
        "restore it again",
    ] {
        assert!(!all.contains(wrong), "{wrong}: {all}");
    }
    let warned = |item: &str, text: &str| {
        let item = report.items.iter().find(|i| i.item == item).unwrap();
        let mut said = item.warnings.clone();
        said.push(match &item.outcome {
            Outcome::Done { detail } => detail.clone(),
            Outcome::Skipped { reason } => reason.clone(),
            Outcome::Failed { error } => error.clone(),
        });
        assert!(said.iter().any(|s| s == text), "{item:#?}");
    };
    let not_installed = "the old phone's version of the app could not be installed";
    warned("permissions:com.example.chat", not_installed);
    warned(
        "appdata:com.example.chat",
        "the phone has an older version of this app (5) than the old phone (7); its data was left as it is",
    );
    warned(
        "appmedia:com.example.chat",
        "the old phone's version of this app was not installed: if you remove the app from the phone, Android deletes these files too, so run the move again afterwards",
    );
    warned("deviceid", &format!("{CHAT}: {not_installed}"));
    warned(
        "photos:DCIM",
        "1 files moved (0.0 MB), 0 already there, 0 kept the phone's own version",
    );
    warned(
        "files:Download",
        "kept the phone's own Download/doc.pdf (4 bytes; the old phone's is 3000 bytes)",
    );
    warned(
        "files:Download",
        "kept the phone's own file Download/d: the old phone has a folder there; 1 file in it was not moved",
    );
    warned(
        "files:Download",
        "kept the phone's own folder Download/x: the old phone has a file there, which was not moved",
    );
}

/// What is planned before a move, as its preview and its question are, waits for a phone that
/// was restarted and is locked, as the move does: a locked phone shows none of its files.
#[test]
fn a_plan_before_the_move_waits_for_a_locked_phone() {
    let (old, new) = (old_phone(), rooted_target());
    old.lock();
    let mut waiting = Vec::new();
    let ready = wait_for_phones(
        &old,
        &new,
        None,
        Duration::from_secs(5),
        &mut |e: &Event| {
            if let Event::Waiting { reason } = e {
                waiting.push(reason.clone());
                old.unlock();
            }
        },
    );
    assert!(ready.is_ok(), "{ready:?}");
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert!(waiting[0].contains("Unlock it"), "{waiting:?}");
    let plan = plan_transfer(&old, &new, None, None, &[]).unwrap();
    assert!(
        plan.restore.media.iter().any(|(s, _)| s.contains("DCIM")),
        "{plan:?}"
    );

    // Nobody unlocks it: the same error as the move's.
    old.lock();
    let err = wait_for_phones(
        &old,
        &new,
        None,
        Duration::from_millis(50),
        &mut |_: &Event| {},
    );
    let err = err.unwrap_err();
    assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
    assert!(err.to_string().contains("locked"), "{err}");
}

/// Both phones show the user's folders; `odd` never says whether it is locked.
fn phones_one_unclear(odd_is_old: bool) -> (FakeDevice, FakeDevice) {
    let (old, new) = (old_phone(), rooted_target());
    for d in [&old, &new] {
        d.put_file(&format!("{R}/Download/x"), b"x", 1);
        d.put_file(&format!("{R}/Android/y"), b"y", 1);
    }
    let odd = if odd_is_old { &old } else { &new };
    odd.is_unclear_about_its_user(u32::MAX, 0, "ODD_STATE", "");
    (old, new)
}

/// How often `dev` was asked whether its user is unlocked.
fn lock_looks(dev: &FakeDevice) -> usize {
    let log = dev.log().into_iter();
    log.filter(|c| c.contains("get-started-user-state")).count()
}

/// The note says which phone it is about, also for the old phone, whose note was lost.
#[test]
fn the_lock_state_note_names_its_phone() {
    for odd_is_old in [true, false] {
        let (old, new) = phones_one_unclear(odd_is_old);
        let mut said = Vec::new();
        let mut note = |e: &Event| {
            if let Event::Notice { message } = e {
                said.push(message.clone());
            }
        };
        let wait = Duration::from_millis(300);
        let unclear = wait_for_phones(&old, &new, None, wait, &mut note).unwrap();
        let (serial, phone) = match odd_is_old {
            true => ("OLD01", "the old phone"),
            false => ("NEW01", "the new phone"),
        };
        assert_eq!(unclear, [serial]);
        let want = format!(
            "phonehop could not read {phone}'s lock state, so it goes by {phone}'s storage: the user's folders are there, so {phone} is unlocked."
        );
        assert_eq!(said, [want]);
    }
}

/// The move itself puts right what an earlier run left on a phone first, and finds there
/// that the phone does not say its lock state: the note is said for either phone, once.
#[test]
fn the_lock_state_note_is_said_while_an_earlier_run_is_put_right() {
    for odd_is_old in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = phones_one_unclear(odd_is_old);
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Photos]);
        j.target.reconnect_timeout = Duration::from_millis(300);
        let serial = if odd_is_old { "OLD01" } else { "NEW01" };
        let change = crate::journal::Change::Setting {
            namespace: "global".into(),
            key: "verifier_verify_adb_installs".into(),
            old: Some("1".into()),
        };
        j.target.journal.record(serial, change).unwrap();
        let mut said = Vec::new();
        let report = run_transfer(j, &mut |e: &Event| {
            if let Event::Notice { message } = e {
                said.push(message.clone());
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{report:#?}");
        let phone = if odd_is_old {
            "the old phone"
        } else {
            "the new phone"
        };
        let notes: Vec<&String> = said.iter().filter(|n| n.contains("lock state")).collect();
        let want = format!("phonehop could not read {phone}'s lock state");
        assert!(
            notes.len() == 1 && notes[0].starts_with(&want),
            "{odd_is_old}: {said:#?}"
        );
    }
}

/// A kept copy is a backup of the old phone, then a restore to the new one. Both take the
/// phones that the wait before the question found not saying their lock state: no second full
/// wait, and the note is not said again.
#[test]
fn a_kept_copy_goes_by_what_the_first_wait_found() {
    for odd_is_old in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = phones_one_unclear(odd_is_old);
        let wait = Duration::from_millis(300);
        let mut said = Vec::new();
        let mut note = |e: &Event| {
            if let Event::Notice { message } = e {
                said.push(message.clone());
            }
        };
        let unclear = wait_for_phones(&old, &new, None, wait, &mut note).unwrap();
        let before = lock_looks(&old) + lock_looks(&new);
        let mut backup = job(&old, tmp.path());
        backup.password = Some(crate::format::Password::new("pw"));
        backup.work_factor = Some(10);
        backup.only = Some(vec![CategoryId::Photos]);
        backup.reconnect_timeout = wait;
        backup.lock_unclear = unclear.clone();
        let restore = |dir: std::path::PathBuf| {
            let mut j = RestoreJob::new(&new, dir);
            j.password = Some(crate::format::Password::new("pw"));
            j.reconnect_timeout = wait;
            j.journal = Journal::new(tmp.path().join(".state"));
            j.lock_unclear = unclear.clone();
            j
        };
        let (_, reports) = run_transfer_with_copy(backup, &new, restore, &mut note).unwrap();
        assert!(reports.iter().all(|r| r.exit_code() == 0), "{reports:#?}");
        // A full wait asks about 80 times.
        let looks = lock_looks(&old) + lock_looks(&new) - before;
        assert!(looks < 30, "{odd_is_old}: {looks} looks");
        let told = said.iter().filter(|n| n.contains("lock state")).count();
        assert_eq!(told, 1, "{said:#?}");
    }
}

/// A phone that never says whether it is locked is given the full wait once, and then goes by
/// its storage: the move that follows the question does not wait for it again, nor say so
/// twice.
#[test]
fn a_phone_that_does_not_say_its_lock_state_is_waited_for_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (old_phone(), rooted_target());
    new.put_file(&format!("{R}/Download/x"), b"x", 1);
    new.put_file(&format!("{R}/Android/y"), b"y", 1);
    new.is_unclear_about_its_user(u32::MAX, 0, "ODD_STATE", "");
    let wait = Duration::from_millis(300);
    let mut said = Vec::new();
    let mut note = |e: &Event| {
        if let Event::Notice { message } = e {
            said.push(message.clone());
        }
    };
    let unclear = wait_for_phones(&old, &new, None, wait, &mut note).unwrap();
    assert_eq!(unclear, ["NEW01"]);
    let looks = || {
        let log = new.log().into_iter();
        log.filter(|c| c.contains("get-started-user-state")).count()
    };
    let before = looks();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.reconnect_timeout = wait;
    j.target.lock_unclear = unclear;
    let report = run_transfer(j, &mut note).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    // A move asks about 13 times anyway; a second full wait, about 80 times.
    assert!(looks() - before < 30, "{} looks", looks() - before);
    let told = said.iter().filter(|n| n.contains("lock state")).count();
    assert_eq!(told, 1, "{said:#?}");
}
