//! Whole jobs from the backup of an iPhone.

use std::path::{Path, PathBuf};

use crate::Error;
use crate::device::STORAGE_ROOT as R;
use crate::engine::{AnyBackup, ExportJob, look, run_export, run_restore};
use crate::fake_phone::FakeDevice;
use crate::format::Password;
use crate::iphone::made_up::iphone;
use crate::iphone::test_backup::TestBackup;
use crate::iphone::{CAMERA_ROLL, HOME};
use crate::journal::Journal;
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::stop::StopFlag;
use crate::test_support::{backup_of, restore_job, source_phone};

const BOOK: &str = "Library/AddressBook/AddressBook.sqlitedb";

fn written(backup: TestBackup, dir: &Path) -> PathBuf {
    let folder = dir.join("00008030-001A");
    std::fs::create_dir(&folder).unwrap();
    backup.write(&folder);
    folder
}

fn restore(job: crate::engine::RestoreJob<'_>) -> (Report, Vec<String>) {
    let mut notices = Vec::new();
    let report = run_restore(job, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    });
    (report.unwrap(), notices)
}

fn says(r: &Report, item: &str) -> String {
    let found = r.items.iter().find(|i| i.item == item);
    match &found.unwrap_or_else(|| panic!("{item}: {r:?}")).outcome {
        Outcome::Done { detail } => detail.clone(),
        Outcome::Skipped { reason } => format!("skipped: {reason}"),
        Outcome::Failed { error } => format!("FAILED: {error}"),
    }
}

/// A second restore adds nothing, and nothing of the iPhone stays on the computer.
#[test]
fn an_iphone_goes_to_the_new_phone_once() {
    for pw in [None, Some("pw")] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = written(iphone(40, 10).password(pw), tmp.path());
        let dev = FakeDevice::android(34);
        let (r, notices) = restore(restore_job(&dev, &backup, pw));
        assert_eq!(r.exit_code(), 0, "{r:?}");
        assert_eq!(says(&r, "contacts"), "40 contacts added");
        assert_eq!(says(&r, "calls"), "40 calls added");
        assert_eq!(says(&r, "calendar"), "40 events added");
        let photos = says(&r, "photos:DCIM");
        assert!(photos.starts_with("40 files restored"), "{photos}");
        let has = |part: &str| notices.iter().any(|n| n.contains(part));
        assert!(has("1 photo in the Hidden album"), "{notices:?}");
        assert!(has("1 photo in Recently Deleted"), "{notices:?}");
        assert!(dev.exists(&format!("{R}/DCIM/100APPLE/IMG_0001.PNG")));

        let (r, _) = restore(restore_job(&dev, &backup, pw));
        assert_eq!(
            says(&r, "contacts"),
            "0 contacts added, 40 already on the phone"
        );
        assert_eq!(says(&r, "calls"), "0 calls added, 40 already on the phone");
        assert_eq!(
            says(&r, "calendar"),
            "0 events added, 40 already on the phone"
        );
        assert!(says(&r, "photos:DCIM").starts_with("0 files restored (0.0 MB), 40 already"));
        let passed = tmp.path().join(".state/iphone");
        let left = std::fs::read_dir(passed).unwrap().map(|e| e.unwrap());
        let left: Vec<_> = left.filter(|e| e.path().is_dir()).collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// Each category says why it is not there; asked for alone, the restore says it, too.
#[test]
fn what_an_iphone_does_not_have_is_said() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(iphone(2, 0), tmp.path());
    let dev = FakeDevice::android(34);
    let only = |c: CategoryId| {
        let mut j = restore_job(&dev, &backup, None);
        j.only = Some(vec![c]);
        run_restore(j, &mut |_: &Event| {}).unwrap_err().to_string()
    };
    for c in [
        CategoryId::Apps,
        CategoryId::Files,
        CategoryId::Wifi,
        CategoryId::AppData,
    ] {
        let why = only(c);
        assert!(why.contains("nothing that Android can use here"), "{why}");
    }
    let few = tempfile::tempdir().unwrap();
    let few = written(
        TestBackup::new().file(HOME, "Library/x", b"x", 1),
        few.path(),
    );
    let of = |c: CategoryId| {
        let journal = Journal::new(tmp.path().join(".state"));
        let b = AnyBackup::open(&few, None, false, &journal, &StopFlag::default()).unwrap();
        let lacks = b.manifest().unwrap().iphone_lacks();
        lacks.iter().find(|(l, _)| *l == c).unwrap().1.message()
    };
    assert_eq!(
        of(CategoryId::Calls),
        "Only an encrypted iPhone backup has it: switch on \"Encrypt local backup\" and back up again"
    );
    assert_eq!(of(CategoryId::Contacts), "Not in this iPhone backup");
    assert_eq!(of(CategoryId::Photos), "Not in this iPhone backup");
}

/// Nobody named the calls, but somebody would miss them.
#[test]
fn a_restore_says_what_the_iphone_lacks() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = TestBackup::new().file(HOME, "Library/x", b"x", 1);
    let backup = backup.file(CAMERA_ROLL, "Media/DCIM/100APPLE/IMG_0001.JPG", b"photo", 1);
    let backup = written(backup, tmp.path());
    let dev = FakeDevice::android(34);
    let (r, _) = restore(restore_job(&dev, &backup, None));
    assert_eq!(r.exit_code(), 0, "{r:?}");
    let calls = says(&r, "calls");
    assert!(
        calls.contains("switch on \"Encrypt local backup\""),
        "{calls}"
    );
    assert_eq!(says(&r, "contacts"), "skipped: Not in this iPhone backup");
    assert!(says(&r, "messages").starts_with("skipped: "));
    assert!(!r.items.iter().any(|i| i.item == "apps"), "{r:?}");
}

/// The photos come without the library, and the other categories as always.
#[test]
fn a_damaged_photo_library_stops_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE ZASSET (ZFILENAME)")
        .unwrap();
    let mut library = conn.serialize("main").unwrap().to_vec();
    library[4096..].fill(0xff);
    let backup = iphone(3, 0).file(CAMERA_ROLL, "Media/PhotoData/Photos.sqlite", &library, 1);
    let backup = written(backup, tmp.path());
    let dev = FakeDevice::android(34);
    let (r, notices) = restore(restore_job(&dev, &backup, None));
    assert_eq!(says(&r, "contacts"), "3 contacts added");
    let photos = r.items.iter().filter(|i| i.item.starts_with("photos:"));
    let done = |i: &crate::model::report::ItemReport| matches!(i.outcome, Outcome::Done { .. });
    assert!(
        photos.clone().count() > 0 && photos.clone().all(done),
        "{r:?}"
    );
    let told = "all 5 photos and videos are in Pictures/iPhone unsorted";
    assert!(notices.iter().any(|n| n.contains(told)), "{notices:?}");
    let there = |path: &str| dev.exists(&format!("{R}/{path}"));
    assert!(there("Pictures/iPhone unsorted/100APPLE/IMG_0001.PNG"));
    assert!(there("Pictures/iPhone unsorted/.nomedia"));
    assert!(!there("DCIM/100APPLE/IMG_0001.PNG"), "one is hidden");

    let job = export_job(&backup, tmp.path(), None);
    let (dir, r) = run_export(job, &mut |_: &Event| {}).unwrap();
    assert_eq!(says(&r, "contacts"), "3 contacts");
    let photos = dir.join("Photos/Pictures/iPhone unsorted/100APPLE");
    assert!(photos.is_dir() && !dir.join("Photos/DCIM").exists());
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    // The lines of the text are cut.
    let readme = readme.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(readme.contains(told), "{readme}");
}

/// The other categories come all the same.
#[test]
fn a_damaged_database_fails_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = iphone(3, 0).file(HOME, BOOK, b"not a database", 1);
    let backup = written(backup, tmp.path());
    let dev = FakeDevice::android(34);
    let (r, _) = restore(restore_job(&dev, &backup, None));
    assert_ne!(r.exit_code(), 0);
    let contacts = says(&r, "contacts");
    assert!(contacts.starts_with("FAILED: "), "{contacts}");
    assert_eq!(says(&r, "calls"), "3 calls added");
    assert!(says(&r, "photos:DCIM").starts_with("3 files restored"));
}

#[test]
fn hidden_photos_come_only_when_chosen() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(iphone(3, 0), tmp.path());
    let dev = FakeDevice::android(34);
    let mut j = restore_job(&dev, &backup, None);
    j.only = Some(vec![CategoryId::Photos]);
    j.hidden_photos = true;
    let (r, notices) = restore(j);
    assert_eq!(r.exit_code(), 0, "{r:?}");
    assert!(!notices.iter().any(|n| n.contains("Hidden")), "{notices:?}");
    let items = r.items.iter().map(|i| i.item.as_str());
    let folders: Vec<&str> = items.filter(|i| i.starts_with("photos:")).collect();
    let none = |item: &&str| says(&r, item).starts_with("0 files");
    assert!(folders.len() == 2 && !folders.iter().any(none), "{r:?}");

    let tmp = tempfile::tempdir().unwrap();
    let ours = backup_of(&source_phone(), tmp.path(), None);
    let mut j = restore_job(&dev, &ours, None);
    j.hidden_photos = true;
    let e = run_restore(j, &mut |_: &Event| {}).unwrap_err();
    assert!(matches!(e, Error::Usage(_)), "{e}");
}

#[test]
fn an_unfinished_backup_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(iphone(1, 0).interrupted(), tmp.path());
    let dev = FakeDevice::android(34);
    let (_, notices) = restore(restore_job(&dev, &backup, None));
    let said = |n: &String| n.starts_with("The iPhone had not finished this backup");
    assert!(notices.iter().any(said), "{notices:?}");
}

/// Finder's own folder holds one backup for each iPhone.
#[test]
fn a_folder_with_one_backup_is_that_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let one = written(iphone(1, 0).password(Some("pw")), tmp.path());
    let found = look(tmp.path()).unwrap();
    assert_eq!((&found.folder, found.encrypted), (&one, true));
    assert!(found.iphone.is_some());
    let journal = Journal::new(tmp.path().join(".state"));
    let open = |pw: Option<&str>| {
        let pw = pw.map(Password::new);
        AnyBackup::open(
            tmp.path(),
            pw.as_ref(),
            false,
            &journal,
            &StopFlag::default(),
        )
    };
    assert!(matches!(open(Some("no")), Err(Error::WrongPassword)));
    assert!(matches!(open(None), Err(Error::Usage(_))));
    assert_eq!(open(Some("pw")).unwrap().folder(), one);

    let two = tmp.path().join("00008030-002B");
    std::fs::create_dir(&two).unwrap();
    iphone(1, 0).write(&two);
    let why = look(tmp.path()).unwrap_err().to_string();
    assert!(
        why.contains("001A") && why.contains("002B") && why.contains("choose one"),
        "{why}"
    );

    let none = tempfile::tempdir().unwrap();
    let why = look(none.path()).unwrap_err().to_string();
    assert!(why.contains("not a phonehop backup"), "{why}");
}

fn export_job(backup: &Path, tmp: &Path, pw: Option<&str>) -> ExportJob {
    let mut j = ExportJob::new(backup.into(), tmp.join("out"));
    j.password = pw.map(Password::new);
    j.zone = Zone::from_rule("UTC0");
    j.free_space = |_| Ok(u64::MAX);
    j.journal = Journal::new(tmp.join(".state"));
    j
}

/// The same pages and files as from a phone. The number of the iPhone, which names the folder of
/// its backup, is nowhere.
#[test]
fn an_iphone_is_exported_like_a_phone() {
    for pw in [None, Some("pw")] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = written(iphone(3, 2).password(pw), tmp.path());
        let job = export_job(&backup, tmp.path(), pw);
        let (dir, r) = run_export(job, &mut |_: &Event| {}).unwrap();
        assert_eq!(r.exit_code(), 0, "{r:?}");
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(name, "iPhone_20261229-080000Z_export");
        assert_eq!(says(&r, "contacts"), "3 contacts");
        assert_eq!(says(&r, "calls"), "3 calls");
        assert_eq!(says(&r, "calendar"), "3 events");
        assert!(says(&r, "photos:DCIM").starts_with("3 file(s)"));
        let text = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap();
        assert_eq!(text("Contacts/Phone.vcf").matches("BEGIN:VCARD").count(), 3);
        assert!(text("Calls.html").contains("Person 0001"));
        assert!(
            dir.join("Photos/DCIM/100APPLE/2026-01/IMG_0001.PNG")
                .is_file()
        );
        let readme = text("README.txt");
        for part in [
            "from a backup of an iPhone",
            "Apple iPhone 8",
            "1 photo in the Hidden album",
        ] {
            assert!(readme.contains(part), "{part}: {readme}");
        }
        assert!(!readme.contains("00008030"), "{readme}");
        assert!(!tmp.path().join(".state/iphone/1").exists());
    }
}

#[test]
fn an_export_says_what_the_iphone_lacks() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = iphone(1, 0).file(HOME, BOOK, b"not a database", 1);
    let backup = written(backup, tmp.path());
    let job = export_job(&backup, tmp.path(), None);
    let (dir, r) = run_export(job, &mut |_: &Event| {}).unwrap();
    assert!(says(&r, "contacts").starts_with("FAILED: "));
    assert_eq!(says(&r, "calls"), "1 call");
    let of_android = |c: CategoryId| r.items.iter().any(|i| i.category == c);
    assert!(!of_android(CategoryId::Files) && !of_android(CategoryId::Apps));
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(readme.contains("contacts: "), "{readme}");

    let mut job = export_job(&backup, tmp.path(), None);
    job.only = Some(vec![CategoryId::Files]);
    let why = run_export(job, &mut |_: &Event| {}).unwrap_err();
    let why = why.to_string();
    assert!(why.contains("nothing that Android can use here"), "{why}");

    let mut job = export_job(&backup, tmp.path(), None);
    job.to = backup.join("out");
    let why = run_export(job, &mut |_: &Event| {}).unwrap_err();
    assert!(why.to_string().contains("inside the backup"), "{why}");
}

/// A crash can leave parts behind: nobody can read them.
#[test]
fn what_passes_through_is_encrypted() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(iphone(5, 0), tmp.path());
    let state = tmp.path().join(".state");
    let journal = Journal::new(&state);
    let b = AnyBackup::open(&backup, None, false, &journal, &StopFlag::default()).unwrap();
    let planned = b.manifest().unwrap().parts_of("contacts");
    let parts = b.parts().get(&planned, &mut |_| {}).unwrap();
    assert_eq!(b.parts().reader(&parts).parts().len(), 1);
    let folder = state.join("iphone/1");
    let inside = std::fs::read_dir(&folder).unwrap().next().unwrap();
    let part = inside.unwrap().path().join(&parts[0].path);
    let bytes = std::fs::read(&part).unwrap();
    assert!(bytes.starts_with(b"age-encryption.org/"), "{part:?}");
    b.parts().done_with(&parts);
    assert!(!part.exists());
    drop(b);
    assert!(!folder.exists());
}
