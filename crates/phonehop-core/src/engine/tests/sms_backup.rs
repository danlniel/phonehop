//! Whole jobs from the files of SMS Backup & Restore.

use std::path::{Path, PathBuf};

use crate::engine::{AnyBackup, ExportJob, look, run_export, run_restore};
use crate::fake_phone::FakeDevice;
use crate::format::Password;
use crate::journal::Journal;
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::sms_backup::made_up;
use crate::stop::StopFlag;
use crate::test_support::{backup_of, restore_job};

fn made(dir: &Path, count: usize, pictures: usize) -> PathBuf {
    let folder = dir.join("SMSBackupRestore");
    std::fs::create_dir(&folder).unwrap();
    made_up::write(&folder, count, pictures).unwrap();
    folder
}

fn says(r: &Report, item: &str) -> String {
    let found = r.items.iter().find(|i| i.item == item);
    match &found.unwrap_or_else(|| panic!("{item}: {r:?}")).outcome {
        Outcome::Done { detail } => detail.clone(),
        Outcome::Skipped { reason } => format!("skipped: {reason}"),
        Outcome::Failed { error } => format!("FAILED: {error}"),
    }
}

fn export_job(backup: &Path, to: &Path, state: &Path) -> ExportJob {
    let mut j = ExportJob::new(backup.into(), to.into());
    j.zone = Zone::from_rule("UTC0");
    j.free_space = |_| Ok(u64::MAX);
    j.journal = Journal::new(state.join(".state"));
    j
}

fn open(path: &Path, state: &Path) -> crate::Result<AnyBackup> {
    let journal = Journal::new(state.join(".state"));
    AnyBackup::open(path, None, false, &journal, &StopFlag::default())
}

/// Into the very folder of the files: that is where people are.
#[test]
fn an_export_has_pages_with_names() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 40, 10);
    for _ in 0..2 {
        let job = export_job(&folder, &folder, tmp.path());
        let (dir, r) = run_export(job, &mut |_: &Event| {}).unwrap();
        assert_eq!(r.exit_code(), 0, "{r:?}");
        assert_eq!(says(&r, "messages"), "50 messages");
        assert_eq!(says(&r, "calls"), "40 calls");
        assert_eq!(r.items.len(), 2, "nobody misses apps here: {r:?}");
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("SMS-Backup-Restore_20260101-020000Z_export"),
            "{name}"
        );
        let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap();
        assert!(read("Calls.html").contains("Person 0007 Example"));
        assert!(read("Messages/index.html").contains("Person 0007 Example"));
        assert!(read("README.txt").contains("from files of SMS Backup & Restore"));
        let pictures = std::fs::read_dir(dir.join("Messages/files")).unwrap();
        assert_eq!(pictures.count(), 10);
        assert!(!dir.join("Contacts").exists());
    }
    let passed = tmp.path().join(".state/iphone/1");
    assert!(!passed.exists(), "nothing that passed through stays");
}

#[test]
fn what_the_files_lack_is_said() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 3, 0);
    let calls = folder.join("calls-20260101020000.xml");
    let only = |path: &Path, c: CategoryId| {
        let mut job = export_job(path, &tmp.path().join("out"), tmp.path());
        job.only = Some(vec![c]);
        run_export(job, &mut |_: &Event| {})
            .unwrap_err()
            .to_string()
    };
    let why = only(&folder, CategoryId::Contacts);
    assert!(why.contains("keeps only messages and calls"), "{why}");
    let why = only(&calls, CategoryId::Messages);
    assert!(why.contains("None of these files has messages"), "{why}");
    // Nobody named them, but somebody would miss them.
    let job = export_job(&calls, &tmp.path().join("out"), tmp.path());
    let (_, r) = run_export(job, &mut |_: &Event| {}).unwrap();
    assert!(says(&r, "messages").starts_with("skipped: None of these files has messages"));
    assert_eq!(says(&r, "calls"), "3 calls");
}

#[test]
fn a_cut_off_file_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 5, 0);
    let path = folder.join("sms-20260101020000.xml");
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() - 40]).unwrap();
    let sentence = open(&folder, tmp.path())
        .unwrap()
        .incomplete()
        .unwrap()
        .sentence();
    assert_eq!(
        sentence.unwrap(),
        "These files may not hold everything: sms-20260101020000.xml ends in the middle or is damaged."
    );
    // What came is there, and the export itself says what may be missing.
    let job = export_job(&folder, &tmp.path().join("out"), tmp.path());
    let (dir, r) = run_export(job, &mut |_: &Event| {}).unwrap();
    assert_eq!(says(&r, "messages"), "4 messages");
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(
        readme.contains("may not hold everything: sms-2026"),
        "{readme}"
    );
}

/// What a report says of the messages, it also says before anything is copied.
#[test]
fn a_report_has_what_stays_behind_and_nothing_of_a_message() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 2, 1);
    let draft = "<smses count='1'><sms address='+4917055501' date='1' type='3' body='secret words' contact_name='Nobody Knows'/></smses>";
    std::fs::write(folder.join("sms-2.xml"), draft).unwrap();
    let AnyBackup::SmsBackup(files) = open(&folder, tmp.path()).unwrap() else {
        panic!("not taken for files of the app");
    };
    let before = files.notes();
    assert_eq!(before, ["Messages: left out: 1 message never sent."]);
    let job = export_job(&folder, &tmp.path().join("out"), tmp.path());
    let mut events = Vec::new();
    let (_, r) = run_export(job, &mut |e: &Event| events.push(format!("{e:?}"))).unwrap();
    let item = r.items.iter().find(|i| i.item == "messages").unwrap();
    assert_eq!(item.warnings, ["left out: 1 message never sent"]);
    let all = format!("{r:?} {events:?} {:?}", files.manifest());
    for of_somebody in ["secret", "4917055501", "+1555", "Nobody Knows", "Person 0"] {
        assert!(!all.contains(of_somebody), "{of_somebody}: {all}");
    }
}

/// Each night the app writes all there is into a new file. Nothing is missing then, so nobody is
/// warned, and the README.txt does not say so either.
#[test]
fn what_several_files_repeat_is_a_note() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 3, 1);
    std::fs::write(folder.join("sms-1.xml"), made_up::messages(2, 0)).unwrap();
    std::fs::write(folder.join("calls-1.xml"), made_up::calls(1)).unwrap();
    let notes = [
        "Messages: 2 messages that the files have more than once came once.",
        "Call history: 1 call that the files have more than once came once.",
    ];
    let AnyBackup::SmsBackup(files) = open(&folder, tmp.path()).unwrap() else {
        panic!("not taken for files of the app");
    };
    assert_eq!(files.notes(), notes);
    let export = |only: Option<Vec<CategoryId>>| {
        let mut job = export_job(&folder, &tmp.path().join("out"), tmp.path());
        job.only = only;
        let mut said = Vec::new();
        let (dir, r) = run_export(job, &mut |e: &Event| {
            if let Event::Notice { message } = e {
                said.push(message.clone());
            }
        })
        .unwrap();
        assert!(r.items.iter().all(|i| i.warnings.is_empty()), "{r:?}");
        (
            std::fs::read_to_string(dir.join("README.txt")).unwrap(),
            said,
        )
    };
    let (readme, said) = export(None);
    assert_eq!(said, [notes[1], notes[0]], "in the order of the job");
    assert!(!readme.contains("What is not here"), "{readme}");
    let to_know = readme.split_once("What to know:").unwrap().1;
    assert!(notes.iter().all(|n| to_know.contains(n)), "{readme}");
    assert_eq!(export(Some(vec![CategoryId::Calls])).1, notes[1..]);
}

#[test]
fn which_kind_of_backup_a_path_is() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 1, 0);
    let of = |path: &Path| look(path).unwrap();
    assert_eq!(of(&folder).sms_backup.unwrap().files.len(), 2);
    let one = of(&folder.join("calls-20260101020000.xml"));
    assert_eq!(one.sms_backup.unwrap().files.len(), 1);
    // Beside the files lies the folder of an iPhone backup: the files were named.
    let inside = folder.join("00008030-001A");
    std::fs::create_dir(&inside).unwrap();
    crate::iphone::made_up::iphone(1, 0).write(&inside);
    assert!(of(&folder).iphone.is_none());
    assert!(of(&inside).sms_backup.is_none());

    let error = |path: &Path| look(path).unwrap_err().to_string();
    let other = tmp.path().join("notes.txt");
    std::fs::write(&other, "x").unwrap();
    assert!(error(&other).contains("no file of SMS Backup & Restore"));
    let empty = tmp.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    assert!(error(&empty).contains("not a phonehop backup"));
    for gone in ["gone", "sms-20260101020000.xml", "gone/sms.xml"] {
        let gone = tmp.path().join(gone);
        let said = error(&gone);
        assert!(
            said.starts_with(&format!("{}: nothing is there", gone.display())),
            "{said}"
        );
        assert!(!said.contains("header.json"), "{said}");
    }
    // A password in the app: the only file, so nothing can be read.
    let mut zip = made_up::zipped("sms.xml", &made_up::messages(1, 0));
    zip[6] |= 1;
    let list = zip.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
    zip[list + 8] |= 1;
    let alone = tmp.path().join("alone");
    std::fs::create_dir(&alone).unwrap();
    std::fs::write(alone.join("sms.xml.zip"), zip).unwrap();
    for path in [alone.clone(), alone.join("sms.xml.zip")] {
        assert!(
            error(&path).contains("it has a password"),
            "{}",
            error(&path)
        );
    }
}

#[test]
fn a_password_or_hidden_photos_do_not_fit_these_files() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 1, 0);
    let (journal, stop) = (Journal::new(tmp.path().join(".state")), StopFlag::default());
    let pw = Password::new("pw");
    for (password, hidden) in [(Some(&pw), false), (None, true)] {
        let opened = AnyBackup::open(&folder, password, hidden, &journal, &stop);
        assert!(matches!(opened, Err(crate::Error::Usage(_))));
    }
}

/// A second restore adds nothing, and neither do the files of the night before.
#[test]
fn the_files_go_to_the_new_phone_once() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 40, 10);
    let dev = FakeDevice::android(34);
    let r = run_restore(restore_job(&dev, &folder, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(r.exit_code(), 0, "{r:?}");
    assert_eq!(says(&r, "messages"), "50 messages added");
    assert_eq!(says(&r, "calls"), "40 calls added");
    assert_eq!(r.items.len(), 2, "{r:?}");

    let before =
        made_up::messages(30, 5).replace("backup_date=\"1767232800000\"", "backup_date=\"1\"");
    std::fs::write(folder.join("sms-20251231020000.xml"), before).unwrap();
    let r = run_restore(restore_job(&dev, &folder, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(
        says(&r, "messages"),
        "0 messages added, 50 already on the phone"
    );
    assert_eq!(says(&r, "calls"), "0 calls added, 40 already on the phone");
    let left = std::fs::read_dir(tmp.path().join(".state/iphone")).unwrap();
    let left: Vec<_> = left
        .map(|e| e.unwrap())
        .filter(|e| e.path().is_dir())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// What the old phone's backup by phonehop brought is the same as what the app saved of it.
#[test]
fn the_same_messages_from_a_backup_of_phonehop_come_once() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 6, 3);
    let old = FakeDevice::android(34);
    run_restore(restore_job(&old, &folder, None), &mut |_: &Event| {}).unwrap();
    let backup = backup_of(&old, &tmp.path().join("backups"), None);
    let new = FakeDevice::android(34);
    run_restore(restore_job(&new, &backup, None), &mut |_: &Event| {}).unwrap();
    let r = run_restore(restore_job(&new, &folder, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(
        says(&r, "messages"),
        "0 messages added, 9 already on the phone"
    );
    assert_eq!(says(&r, "calls"), "0 calls added, 6 already on the phone");
}

/// Locked kinds say why, and the others come.
#[test]
fn an_old_phone_takes_what_it_can() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 3, 1);
    let r = run_restore(
        restore_job(&FakeDevice::android(30), &folder, None),
        &mut |_: &Event| {},
    );
    assert_eq!(says(&r.unwrap(), "messages"), "4 messages added");
    let old = FakeDevice::android(28);
    let why = run_restore(restore_job(&old, &folder, None), &mut |_: &Event| {}).unwrap_err();
    assert!(why.to_string().contains("Android 12 or newer"), "{why}");
}

/// The phone is lost in the middle, and comes back.
#[test]
fn a_lost_phone_costs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 40, 10);
    let dev = FakeDevice::android(34);
    dev.disconnect_next_stream(1);
    let r = run_restore(restore_job(&dev, &folder, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(r.exit_code(), 0, "{r:?}");
    let r = run_restore(restore_job(&dev, &folder, None), &mut |_: &Event| {}).unwrap();
    assert!(says(&r, "messages").starts_with("0 messages added, 50"));
}

#[test]
fn a_stop_leaves_nothing_on_the_computer() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 40, 10);
    let dev = FakeDevice::android(34);
    let job = restore_job(&dev, &folder, None);
    job.stop.stop();
    assert!(!matches!(run_restore(job, &mut |_: &Event| {}), Ok(r) if r.exit_code() == 0));
    assert!(!tmp.path().join(".state/iphone/1").exists());
}

/// As an export says it: a note, because nothing is missing.
#[test]
fn a_restore_says_what_several_files_repeat() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path(), 3, 1);
    std::fs::write(folder.join("sms-1.xml"), made_up::messages(2, 0)).unwrap();
    std::fs::write(folder.join("calls-1.xml"), made_up::calls(1)).unwrap();
    let said = |only: Option<Vec<CategoryId>>| {
        let dev = FakeDevice::android(34);
        let mut job = restore_job(&dev, &folder, None);
        job.only = only;
        let mut said = Vec::new();
        let r = run_restore(job, &mut |e: &Event| {
            if let Event::Notice { message } = e {
                said.push(message.clone());
            }
        })
        .unwrap();
        assert!(r.items.iter().all(|i| i.warnings.is_empty()), "{r:?}");
        said.retain(|m| m.contains("more than once"));
        said
    };
    let calls = "Call history: 1 call that the files have more than once came once.";
    let messages = "Messages: 2 messages that the files have more than once came once.";
    assert_eq!(said(None), [calls, messages]);
    assert_eq!(said(Some(vec![CategoryId::Calls])), [calls]);
}
