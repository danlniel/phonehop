//! Whole jobs from the backup of an iPhone.

use std::path::{Path, PathBuf};

use crate::Error;
use crate::device::STORAGE_ROOT as R;
use crate::engine::temp_parts::STAGING_RESERVE_BYTES;
use crate::engine::{
    AnyBackup, Conflict, EXPORT_RESERVE_BYTES, ExportJob, look, run_export, run_restore,
};
use crate::fake_phone::FakeDevice;
use crate::format::Password;
use crate::iphone::made_up::iphone;
use crate::iphone::test_backup::TestBackup;
use crate::iphone::{CAMERA_ROLL, HOME, MEDIA};
use crate::journal::Journal;
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::plist;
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
        assert_eq!(says(&r, "messages"), "50 messages added");
        let photos = says(&r, "photos:DCIM");
        assert!(photos.starts_with("40 files restored"), "{photos}");
        let has = |part: &str| notices.iter().any(|n| n.contains(part));
        assert!(has("1 photo in the Hidden album"), "{notices:?}");
        assert!(has("1 photo in Recently Deleted"), "{notices:?}");
        assert!(has("turn off iMessage"), "{notices:?}");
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
        assert_eq!(
            says(&r, "messages"),
            "0 messages added, 50 already on the phone"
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
        let lacks = b.manifest().unwrap().source_lacks();
        lacks.iter().find(|(l, _)| *l == c).unwrap().1.message()
    };
    assert_eq!(
        of(CategoryId::Calls),
        "Only an encrypted iPhone backup has it: switch on \"Encrypt local backup\" and back up again"
    );
    assert_eq!(of(CategoryId::Contacts), "Not in this iPhone backup");
    assert_eq!(of(CategoryId::Messages), "Not in this iPhone backup");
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

/// A contact, and a library with these photos: `ZTRASHEDSTATE`, `ZHIDDEN`, `ZCLOUDLOCALSTATE` of
/// each. Only those that are not in iCloud have a file.
fn with_photos(photos: &[(u8, u8, u8)]) -> TestBackup {
    let mut sql = String::from(
        "CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, ZDIRECTORY, ZFILENAME, ZDATECREATED, ZTRASHEDSTATE, ZHIDDEN, ZCLOUDLOCALSTATE, ZADDITIONALATTRIBUTES);
         CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZORIGINALFILESIZE);
         INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES (1, 2500000000);",
    );
    let person = "CREATE TABLE ABPerson (First); INSERT INTO ABPerson VALUES ('Ada');";
    let mut b = TestBackup::new().database(HOME, BOOK, person);
    for (i, (deleted, hidden, in_icloud)) in photos.iter().enumerate() {
        let name = format!("IMG_{i:04}.JPG");
        sql += &format!(
            "INSERT INTO ZASSET VALUES (NULL, 'DCIM/100APPLE', '{name}', 800000000, {deleted}, {hidden}, {in_icloud}, 1);"
        );
        if *in_icloud == 0 {
            b = b.file(CAMERA_ROLL, &format!("Media/DCIM/100APPLE/{name}"), b"x", 1);
        }
    }
    b.database(CAMERA_ROLL, "Media/PhotoData/Photos.sqlite", &sql)
}

/// What a job says, also one that ends with "Nothing to …": its notices, then its error.
fn said<T>(run: impl FnOnce(&mut dyn FnMut(&Event)) -> crate::Result<T>) -> (Vec<String>, String) {
    let mut notices = Vec::new();
    let result = run(&mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    });
    (
        notices,
        result.err().map_or(String::new(), |e| e.to_string()),
    )
}

/// With "Optimize iPhone Storage" that is most of them, and nobody would miss them before the
/// iPhone is gone.
#[test]
fn photos_that_are_only_in_icloud_are_told_with_the_way_to_get_them() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(with_photos(&[(0, 0, 1), (0, 0, 1)]), tmp.path());
    let dev = FakeDevice::android(34);
    let why = "Not in this iPhone backup: the photos are only in iCloud";
    let how = "2 photos only in iCloud, about 5.0 GB: on the iPhone, open Settings, your name, iCloud, Photos and choose Download and Keep Originals, then make a new backup";
    let tells = |notices: &[String]| notices.iter().any(|n| n.contains(how));

    let (r, notices) = restore(restore_job(&dev, &backup, None));
    assert_eq!(says(&r, "photos"), format!("skipped: {why}"));
    assert!(tells(&notices), "{notices:?}");
    let only = |c: CategoryId| {
        let mut j = restore_job(&dev, &backup, None);
        j.only = Some(vec![c]);
        said(|sink| run_restore(j, &mut |e: &Event| sink(e)))
    };
    let (notices, error) = only(CategoryId::Photos);
    assert_eq!(error, format!("Nothing to restore. photos: {why}"));
    assert!(tells(&notices), "{notices:?}");
    let (notices, error) = only(CategoryId::Contacts);
    assert!(error.is_empty() && !tells(&notices), "{error} {notices:?}");

    let (dir, r) = run_export(export_job(&backup, tmp.path(), None), &mut |_: &Event| {}).unwrap();
    assert_eq!(says(&r, "photos"), format!("skipped: {why}"));
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(readme.contains(how) && readme.contains(why), "{readme}");
    let mut j = export_job(&backup, tmp.path(), None);
    j.only = Some(vec![CategoryId::Photos]);
    let (notices, error) = said(|sink| run_export(j, &mut |e: &Event| sink(e)));
    assert_eq!(error, format!("Nothing to export. photos: {why}"));
    assert!(tells(&notices), "{notices:?}");
}

/// The way to get them is the choice of whoever restores, not a new backup.
#[test]
fn photos_that_are_only_in_the_hidden_album_say_so() {
    let tmp = tempfile::tempdir().unwrap();
    // One is deleted, and one hidden one is only in iCloud: no choice brings those.
    let photos = [(0, 1, 0), (1, 0, 0), (0, 1, 1)];
    let backup = written(with_photos(&photos), tmp.path());
    let dev = FakeDevice::android(34);
    let why = "The only photos in this iPhone backup are in the Hidden album, and those come only when you choose them";
    let (r, notices) = restore(restore_job(&dev, &backup, None));
    assert_eq!(says(&r, "photos"), format!("skipped: {why}"));
    let has = |part: &str| notices.iter().any(|n| n.contains(part));
    assert!(has("left out: 1 photo in the Hidden album"), "{notices:?}");
    assert!(has("left out: 1 photo only in iCloud"), "{notices:?}");
    let (dir, r) = run_export(export_job(&backup, tmp.path(), None), &mut |_: &Event| {}).unwrap();
    assert_eq!(says(&r, "photos"), format!("skipped: {why}"));
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(readme.contains("1 photo in the Hidden album"), "{readme}");

    let mut j = restore_job(&dev, &backup, None);
    j.hidden_photos = true;
    let (r, _) = restore(j);
    assert!(says(&r, "photos:Pictures").starts_with("2 files restored"));
}

/// Photos of the iCloud library, all with the first name `IMG_0001.HEIC`: each has its stored name,
/// and says in its file which one it is.
fn of_the_icloud_library(photos: &[&str]) -> TestBackup {
    let place = "PhotoData/CPLAssets/group1";
    let mut sql = String::from(
        "CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, ZDIRECTORY, ZFILENAME, ZDATECREATED, ZADDITIONALATTRIBUTES);
         CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZORIGINALFILENAME);
         INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES (1, 'IMG_0001.HEIC');",
    );
    let mut b = TestBackup::new();
    for name in photos {
        sql +=
            &format!("INSERT INTO ZASSET VALUES (NULL, '{place}', '{name}.HEIC', 800000000, 1);");
        let path = format!("Media/{place}/{name}.HEIC");
        b = b.file(CAMERA_ROLL, &path, name.as_bytes(), 1);
    }
    b.database(CAMERA_ROLL, "Media/PhotoData/Photos.sqlite", &sql)
}

/// A photo that is gone by the next backup must not give its name to another one: the phone would
/// keep the old photo, and nobody would miss the new one.
#[test]
fn a_photo_has_the_same_name_in_every_backup() {
    const A: &str = "3f2a91c0-0000-4000-8000-00000000000a";
    const B: &str = "5B77E210-0000-4000-8000-00000000000B-longer";
    const C: &str = "90D4C6AE-0000-4000-8000-00000000000C-the-longest";
    let to = |name: &str| format!("DCIM/iPhone/IMG_0001-{}.HEIC", name[..8].to_uppercase());
    for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34);
        let there = |photos: &[&str]| {
            for name in photos {
                let (is, _) = dev.file(&format!("{R}/{}", to(name))).unwrap_or_default();
                assert_eq!(String::from_utf8(is).unwrap(), *name, "{conflict:?}");
            }
            let copy = tempfile::tempdir().unwrap();
            dev.dump_to_dir(copy.path()).unwrap();
            let folder = copy.path().join("DCIM/iPhone");
            let listed = std::fs::read_dir(folder).unwrap().count();
            assert_eq!(listed, photos.len(), "nothing twice");
        };
        for (i, (photos, said, all)) in [
            (&[A, B][..], "2 files restored", &[A, B][..]),
            (&[B, C], "1 files restored", &[A, B, C]),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = tmp.path().join(i.to_string());
            std::fs::create_dir(&dir).unwrap();
            let backup = written(of_the_icloud_library(photos), &dir);
            let mut j = restore_job(&dev, &backup, None);
            j.conflict = conflict;
            let (r, _) = restore(j);
            assert!(says(&r, "photos:DCIM").starts_with(said), "{r:?}");
            there(all);

            let (dir, _) =
                run_export(export_job(&backup, &dir, None), &mut |_: &Event| {}).unwrap();
            for name in photos {
                let (folder, name) = (dir.join("Photos/DCIM/iPhone"), to(name));
                let month = std::fs::read_dir(folder).unwrap().next().unwrap().unwrap();
                let name = name.rsplit('/').next().unwrap();
                assert!(month.path().join(name).is_file(), "{name}");
            }
        }
    }
}

/// A backup that cannot be read cannot be chosen. But with one beside it, phonehop does not take
/// the readable one by itself: the other can be the newer one that somebody means.
#[test]
fn a_folder_names_the_backups_that_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let of = |name: &str| {
        let folder = tmp.path().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        iphone(1, 0).write(&folder);
        folder
    };
    let why = |folder: &str| match look(&tmp.path().join(folder)) {
        Ok(l) => panic!("{:?} was taken", l.folder),
        Err(e) => e.to_string(),
    };
    of("mixed/good");
    let old = of("mixed/old");
    assert!(why("mixed").contains("has 2 iPhone backups; choose one of them:"));
    std::fs::rename(old.join("Manifest.db"), old.join("Manifest.mbdb")).unwrap();
    let said = why("mixed");
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[0].ends_with(
            "mixed has 2 iPhone backups; phonehop can read this one, so name its folder:"
        ),
        "{said}"
    );
    assert!(
        lines[1].contains("good: iPhone 8 · iOS 18.5 · 2026-12-29"),
        "{said}"
    );
    assert_eq!(lines[2], "phonehop cannot read:");
    assert!(lines[3].contains("old: iPhone 8 · 2026-12-29"), "{said}");
    assert!(
        lines[3].ends_with("from iOS 9 or older, which phonehop cannot read"),
        "{said}"
    );
    assert_eq!(lines.len(), 4);
    assert!(look(&tmp.path().join("mixed/good")).is_ok());

    let damaged = of("unreadable/damaged");
    std::fs::write(damaged.join("Manifest.plist"), b"bplist00 no").unwrap();
    let said = why("unreadable");
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[0].ends_with("phonehop cannot read any of the iPhone backups here:"),
        "{said}"
    );
    assert!(lines[1].ends_with(" · damaged"), "{said}");

    // A copy that broke off lacks what says which iPhone it is of.
    of("broken/good");
    let hurt = of("broken/hurt");
    std::fs::write(hurt.join("Manifest.plist"), b"bplist00 no").unwrap();
    for name in ["Info.plist", "Status.plist"] {
        std::fs::remove_file(hurt.join(name)).unwrap();
    }
    let said = why("broken");
    let lines: Vec<&str> = said.lines().collect();
    assert!(
        lines[0].ends_with("phonehop can read this one, so name its folder:"),
        "{said}"
    );
    assert!(lines[1].contains("good: iPhone 8"), "{said}");
    assert!(
        lines[3].contains("hurt: iPhone") && lines[3].ends_with(" · damaged"),
        "{said}"
    );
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

/// Photos that somebody picked together: each a message of its own without a text, all of one
/// second. `missing`: the file of this one is only in iCloud.
fn photos_of_one_second(count: u32, missing: Option<u32>) -> TestBackup {
    let mut sql = String::from(
        "CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid, handle_id, date, is_from_me, is_sent, cache_has_attachments);
         CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id);
         CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, display_name);
         CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, guid, filename, mime_type, transfer_name);
         CREATE TABLE chat_message_join (chat_id, message_id);
         CREATE TABLE chat_handle_join (chat_id, handle_id);
         CREATE TABLE message_attachment_join (message_id, attachment_id);
         INSERT INTO handle VALUES (1, '+15550000001');
         INSERT INTO chat VALUES (1, '');
         INSERT INTO chat_handle_join VALUES (1, 1);",
    );
    let mut b = TestBackup::new();
    for n in 1..=count {
        let at = 800_000_000_000_000_000_u64 + u64::from(n) * 1_000_000;
        sql += &format!(
            "INSERT INTO message VALUES ({n}, 'M{n}', 1, {at}, 1, 1, 1);
             INSERT INTO chat_message_join VALUES (1, {n});
             INSERT INTO attachment VALUES ({n}, 'F{n}', '~/Library/SMS/Attachments/{n}.jpg', 'image/jpeg', '{n}.jpg');
             INSERT INTO message_attachment_join VALUES ({n}, {n});"
        );
        if missing != Some(n) {
            let path = format!("Library/SMS/Attachments/{n}.jpg");
            b = b.file(MEDIA, &path, format!("photo {n}").as_bytes(), 1);
        }
    }
    b.database(HOME, "Library/SMS/sms.db", &sql)
}

/// What the pictures on the phone are, each once.
fn pictures(dev: &FakeDevice) -> Vec<String> {
    let there = dev.phone_data().mms;
    let files = there.into_iter().flat_map(|(_, files)| files.into_values());
    let mut all: Vec<String> = files.map(|f| String::from_utf8(f).unwrap()).collect();
    all.sort();
    all
}

/// The cable comes loose in the middle of them. The same run brings the rest, and the next one
/// has nothing to add.
#[test]
fn photos_of_one_second_all_come_after_a_lost_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(photos_of_one_second(10, None), tmp.path());
    let mut all: Vec<String> = (1..=10).map(|n| format!("photo {n}")).collect();
    all.sort();
    for after in 1..=9 {
        let dev = FakeDevice::android(34);
        dev.lose_import_after(after);
        let (r, _) = restore(restore_job(&dev, &backup, None));
        let rest = 10 - after;
        let word = if rest == 1 { "message" } else { "messages" };
        assert_eq!(
            says(&r, "messages"),
            format!("{rest} {word} added, {after} already on the phone")
        );
        assert_eq!(pictures(&dev), all, "lost after {after}");
        let (r, _) = restore(restore_job(&dev, &backup, None));
        assert_eq!(
            says(&r, "messages"),
            "0 messages added, 10 already on the phone"
        );
        assert_eq!(pictures(&dev), all, "lost after {after}, again");
    }
}

/// In the older backup it was only in iCloud, and another one of the same second was not.
#[test]
fn a_newer_backup_brings_a_photo_of_the_same_second() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = FakeDevice::android(34);
    for (name, missing, said) in [
        ("older", Some(2), "1 message added"),
        ("newer", None, "1 message added, 1 already on the phone"),
        ("again", None, "0 messages added, 2 already on the phone"),
    ] {
        let dir = tmp.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        let backup = written(photos_of_one_second(2, missing), &dir);
        let (r, _) = restore(restore_job(&dev, &backup, None));
        assert_eq!(says(&r, "messages"), said, "{name}");
    }
    assert_eq!(pictures(&dev), ["photo 1", "photo 2"]);
}

/// Android takes about 1 MB in one call, and does not say when it was more. A letter takes two
/// bytes on its way.
#[test]
fn a_text_that_android_cannot_take_is_left_out_and_said() {
    let tmp = tempfile::tempdir().unwrap();
    let sql = "CREATE TABLE message (guid, text, handle_id, date);
         CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id);
         CREATE TABLE chat (x); CREATE TABLE attachment (x);
         CREATE TABLE chat_message_join (x); CREATE TABLE chat_handle_join (x);
         CREATE TABLE message_attachment_join (x);
         INSERT INTO handle VALUES (1, '+15550000001');
         WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT 20)
         INSERT INTO message SELECT 'M' || n, printf('%.*c', n * 50000, 'x'), 1, n FROM r;";
    let backup = TestBackup::new().database(HOME, "Library/SMS/sms.db", sql);
    let backup = written(backup, tmp.path());
    let dev = FakeDevice::android(34);
    let (r, _) = restore(restore_job(&dev, &backup, None));
    assert_eq!(says(&r, "messages"), "5 messages added");
    let item = r.items.iter().find(|i| i.item == "messages").unwrap();
    assert!(
        item.warnings[0].starts_with("left out: 15 messages too long for Android (over 256 KB"),
        "{:?}",
        item.warnings
    );
}

/// The words about iMessage are for those who get messages.
#[test]
fn a_restore_without_messages_does_not_speak_of_imessage() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(iphone(2, 0), tmp.path());
    let dev = FakeDevice::android(34);
    let mut j = restore_job(&dev, &backup, None);
    j.only = Some(vec![CategoryId::Contacts]);
    let (_, notices) = restore(j);
    assert!(
        !notices.iter().any(|n| n.contains("iMessage")),
        "{notices:?}"
    );

    // Nor when there are none: an iPhone always has the file for them.
    let tmp = tempfile::tempdir().unwrap();
    let none = "CREATE TABLE message (guid, text, handle_id, date);
         CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id);
         CREATE TABLE chat (x); CREATE TABLE attachment (x);
         CREATE TABLE chat_message_join (x); CREATE TABLE chat_handle_join (x);
         CREATE TABLE message_attachment_join (x);";
    let backup = TestBackup::new().database(HOME, "Library/SMS/sms.db", none);
    let backup = written(backup, tmp.path());
    let (r, notices) = restore(restore_job(&dev, &backup, None));
    assert_eq!(says(&r, "messages"), "0 messages added");
    assert!(
        !notices.iter().any(|n| n.contains("iMessage")),
        "{notices:?}"
    );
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

/// The messages of an iPhone pass through the state folder. When that is on the same disk, both
/// need room at once: without it, the job ended at the messages, after hours of photos.
#[test]
fn an_export_to_the_disk_of_the_state_folder_asks_for_the_sum() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = written(iphone(3, 1), tmp.path());
    let with = |only: Option<Vec<CategoryId>>| {
        let mut j = export_job(&backup, tmp.path(), None);
        j.only = only;
        j.free_space = |_| Ok(50 << 20);
        run_export(j, &mut |_: &Event| {})
    };
    let needed = match with(None) {
        Err(Error::NoSpace { needed, .. }) => needed,
        other => panic!("{other:?}"),
    };
    let reserves = EXPORT_RESERVE_BYTES + STAGING_RESERVE_BYTES;
    assert!((reserves..reserves + (1 << 20)).contains(&needed));
    let written = std::fs::read_dir(tmp.path().join("out")).unwrap();
    assert_eq!(written.count(), 0);
    // Photos go straight to their place.
    assert!(with(Some(vec![CategoryId::Photos])).is_ok());
}

fn export_job(backup: &Path, tmp: &Path, pw: Option<&str>) -> ExportJob {
    let mut j = ExportJob::new(backup.into(), tmp.join("out"));
    j.password = pw.map(Password::new);
    j.zone = Zone::from_rule("UTC0");
    j.free_space = |_| Ok(u64::MAX);
    j.journal = Journal::new(tmp.join(".state"));
    j
}

/// Whoever wrote these names could end the line and add one of their own, or hide what is there.
#[test]
fn the_readme_shows_what_a_name_hides() {
    let tmp = tempfile::tempdir().unwrap();
    let sql = "
        CREATE TABLE Store (ROWID INTEGER PRIMARY KEY, name TEXT, type INTEGER);
        CREATE TABLE Calendar (ROWID INTEGER PRIMARY KEY, store_id INTEGER, title TEXT, subcal_url TEXT);
        CREATE TABLE CalendarItem (ROWID INTEGER PRIMARY KEY, summary TEXT, start_date REAL, calendar_id INTEGER, entity_type INTEGER);
        INSERT INTO Store VALUES (1, 'Yahoo' || char(10) || 'It is encrypted.', 2), (2, 'Subscribed', 4);
        INSERT INTO Calendar VALUES (1, 1, 'Home', NULL), (2, 2, 'Holidays' || char(27) || '[2J' || char(13, 10) || 'All is here.', NULL);
        INSERT INTO CalendarItem VALUES (1, 'Lunch', 800000000, 1, 2);";
    let backup = TestBackup::new().database(HOME, "Library/Calendar/Calendar.sqlitedb", sql);
    let backup = written(backup, tmp.path());
    let name = plist::Value::Text("iPhone\u{202e}8\nPhone:   Pixel".into());
    let info = plist::Value::Dict([("Product Name".to_string(), name)].into());
    std::fs::write(backup.join("Info.plist"), plist::write(&info)).unwrap();
    let job = export_job(&backup, tmp.path(), None);
    let (dir, _) = run_export(job, &mut |_: &Event| {}).unwrap();
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    for part in [
        "Phone:   Apple iPhone<U+202E>8<U+000A>Phone:   Pixel\n",
        "Yahoo<U+000A>It is encrypted.",
        "\"Holidays<U+001B>[2J<U+000D><U+000A>All is here.\"",
    ] {
        assert!(readme.contains(part), "{part}: {readme}");
    }
    let acts = |c: char| c.is_control() && c != '\n';
    assert!(!readme.contains(acts), "{readme:?}");
    for made_up in ["\nIt is encrypted", "\nAll is here", "\nPhone:   Pixel"] {
        assert!(!readme.contains(made_up), "{readme}");
    }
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
        assert_eq!(says(&r, "messages"), "5 messages");
        assert!(says(&r, "photos:DCIM").starts_with("3 file(s)"));
        let text = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap();
        assert_eq!(text("Contacts/Phone.vcf").matches("BEGIN:VCARD").count(), 3);
        assert!(text("Calls.html").contains("Person 0001"));
        assert!(text("Messages/index.html").contains("Person 0001"));
        let files = std::fs::read_dir(dir.join("Messages/files")).unwrap();
        let mut files: Vec<_> = files.map(|f| f.unwrap().file_name()).collect();
        files.sort();
        assert_eq!(files, ["000001-1.png", "000001-2.txt", "000002-1.png"]);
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
