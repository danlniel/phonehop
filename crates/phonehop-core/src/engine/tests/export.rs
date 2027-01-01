//! Whole exports from backups of the fake phone.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::Error;
use crate::atomic_file::noise;
use crate::atomic_file::small_disk::{self, SmallDisk};
use crate::device::STORAGE_ROOT as R;
use crate::engine::{ExportJob, Incomplete, offer_export, run_backup, run_export};
use crate::fake_phone::{FakeDevice, PhoneData};
use crate::format::{BackupDir, Password};
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{
    ADA, BO, CHAT, OWN, OwnerFrom, backup_of, chat, full_backup, job, people_phone,
    phone_with_a_former_sim, rcs_group_phone, source_phone,
};

fn export_job(backup: &Path, to: &Path, pw: Option<&str>) -> ExportJob {
    let mut j = ExportJob::new(backup.into(), to.into());
    j.password = pw.map(Password::new);
    j.zone = Zone::from_rule("WIB-7");
    j.free_space = |_| Ok(u64::MAX);
    j
}

fn export(backup: &Path, to: &Path, pw: Option<&str>) -> (PathBuf, Report) {
    run_export(export_job(backup, to, pw), &mut |_: &Event| {}).unwrap()
}

/// Every file below `dir`, sorted.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let rel = path.strip_prefix(root).unwrap();
                found.push(rel.to_str().unwrap().replace('\\', "/"));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

fn says(r: &Report, item: &str) -> String {
    let found = r.items.iter().find(|i| i.item == item);
    match &found.unwrap_or_else(|| panic!("{item}: {r:?}")).outcome {
        Outcome::Done { detail } => detail.clone(),
        Outcome::Skipped { reason } => format!("skipped: {reason}"),
        Outcome::Failed { error } => format!("FAILED: {error}"),
    }
}

#[test]
fn photos_go_by_month_and_files_stay_where_they_were() {
    for pw in [None, Some("pw")] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&source_phone(), tmp.path(), pw);
        let before = tree(&backup);
        let (dir, report) = export(&backup, &tmp.path().join("out"), pw);
        assert_eq!(report.exit_code(), 0, "{report:?}");
        assert_eq!(
            tree(&dir),
            [
                "Files/Download/doc.pdf",
                "Photos/DCIM/Camera/2020-09/a.jpg",
                "README.txt"
            ]
        );
        let photo = dir.join("Photos/DCIM/Camera/2020-09/a.jpg");
        assert_eq!(std::fs::read(&photo).unwrap(), b"jpeg-a");
        let date = std::fs::metadata(&photo).unwrap().modified().unwrap();
        let secs = date.duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(secs.as_secs(), 1_600_000_000);
        assert_eq!(says(&report, "photos:DCIM"), "1 file(s), 0.0 MB");
        assert_eq!(tree(&backup), before, "the backup is only read");
        let name = backup.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            dir.file_name().unwrap().to_str(),
            Some(&*format!("{name}_export"))
        );
    }
}

/// Apps, their data and passwords stay in the backup, and the export says so.
#[test]
fn what_is_of_no_use_elsewhere_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let (dir, report) = export(&backup, &tmp.path().join("out"), Some("pw"));
    assert_eq!(report.exit_code(), 0, "{report:?}");
    for item in ["apps", "permissions", "appdata", "wifi", "deviceid"] {
        let says = says(&report, item);
        assert!(
            says.starts_with("skipped: ") && says.contains("in the backup"),
            "{says}"
        );
    }
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(readme.contains("NOT encrypted"), "{readme}");
    assert!(readme.contains("wifi: "), "{readme}");
    assert!(!readme.contains("Contacts/"), "there are none: {readme}");
}

#[test]
fn only_takes_what_can_be_exported() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = full_backup(tmp.path());
    let to = tmp.path().join("out");
    let run = |only: CategoryId| {
        let mut j = export_job(&backup, &to, Some("pw"));
        j.only = Some(vec![only]);
        run_export(j, &mut |_: &Event| {})
    };
    let Err(Error::Usage(why)) = run(CategoryId::Wifi) else {
        panic!("an export of passwords")
    };
    assert!(why.contains("wifi") && why.contains("photos"), "{why}");
    // Not in this backup: nothing to do, and no empty folder.
    assert!(matches!(run(CategoryId::AppMedia), Err(Error::Usage(_))));
    assert!(!to.exists());
    let (dir, report) = run(CategoryId::Files).unwrap();
    assert_eq!(tree(&dir), ["Files/Download/doc.pdf", "README.txt"]);
    assert_eq!(report.items.len(), 1, "{report:?}");
}

#[test]
fn app_media_keeps_the_folders_of_each_app() {
    let dev = FakeDevice::android(34);
    dev.install_app(chat());
    let photo = format!("{R}/Android/media/{CHAT}/Chat/Media/IMG-1.jpg");
    dev.put_file(&photo, b"from a friend", 1_600_000_000);
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let there = format!("App media/{CHAT}/Chat/Media/IMG-1.jpg");
    assert_eq!(tree(&dir), [there.as_str(), "README.txt"]);
    assert_eq!(
        says(&report, &format!("appmedia:{CHAT}")),
        "1 file(s), 0.0 MB"
    );
}

/// The storage and `Android/media` can hold files beside the folders, so a backup has them.
#[test]
fn a_file_beside_the_folders_is_exported_too() {
    let dev = source_phone();
    dev.put_file(&format!("{R}/notes.txt"), b"my notes", 1_600_000_000);
    dev.put_file(&format!("{R}/Android/media/.nomedia"), b"", 1_600_000_000);
    dev.put_file(&format!("{R}/Android/media/log.txt"), b"log", 1_600_000_000);
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        tree(&dir),
        [
            "App media/.nomedia",
            "App media/log.txt",
            "Files/Download/doc.pdf",
            "Files/notes.txt",
            "Photos/DCIM/Camera/2020-09/a.jpg",
            "README.txt"
        ]
    );
    let notes = std::fs::read(dir.join("Files/notes.txt")).unwrap();
    assert_eq!(notes, b"my notes");
}

/// FAT32 takes no file over 4 GB: that file is missing, and the others are not. Windows says
/// "disk full" for it.
#[test]
fn a_file_too_large_for_the_drive_costs_only_itself() {
    for answer in [ErrorKind::FileTooLarge, ErrorKind::StorageFull] {
        let dev = FakeDevice::android(34);
        dev.put_file(&format!("{R}/DCIM/big.mp4"), &noise(30_000), 1);
        dev.put_file(&format!("{R}/DCIM/small.jpg"), &noise(3000), 1);
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&dev, tmp.path(), None);
        let to = tmp.path().join("out");
        std::fs::create_dir(&to).unwrap();
        let disk = SmallDisk::with_largest_file(&to, 10_000, answer);
        let (dir, report) = export(&backup, &to, None);
        drop(disk);
        assert_eq!(report.exit_code(), 2, "{report:?}");
        let says = says(&report, "photos:DCIM");
        assert!(
            says.contains("too large for this drive (DCIM/big.mp4)") && says.contains("1 file(s)"),
            "{says}"
        );
        assert_eq!(
            tree(&dir),
            ["Photos/DCIM/1970-01/small.jpg", "README.txt"],
            "{answer}"
        );
    }
}

/// macOS refuses characters that it does not know, and one name must not cost all messages.
#[test]
fn a_character_that_the_drive_refuses_changes_the_name() {
    const ODD: &str = "\u{378}";
    let dev = FakeDevice::android(34);
    for name in ["b_", &format!("b{ODD}")] {
        let path = format!("{R}/DCIM/Trip{ODD}/{name}.jpg");
        dev.put_file(&path, name.as_bytes(), 1);
    }
    let kind = |k: &str| format!("vnd.android.cursor.item/{k}");
    let ada = json!({"account_type": null, "starred": 0, "groups": [], "data": [
        {"mimetype": kind("name"), "data1": format!("Ada{ODD}"), "data2": format!("Ada{ODD}")},
        {"mimetype": kind("phone_v2"), "data1": "+491705551234", "data2": 2},
    ]});
    let calendar = json!({
        "account_type": "LOCAL", "calendar_displayName": format!("Home{ODD}"),
        "calendar_timezone": "Europe/Berlin",
    });
    let day = json!({
        "_id": 1, "title": "All day", "start": {"text": "20260501"},
        "end": {"text": "20260502"}, "reminders": [], "guests": [],
    });
    dev.set_phone_data(PhoneData {
        contacts: vec![(ada, Vec::new())],
        sms: vec![
            json!({"address": "+491705551234", "date": 1000, "type": 1, "read": 1, "body": "hello"}),
        ],
        calendars: vec![(calendar, vec![day])],
        ..PhoneData::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let to = tmp.path().join("out");
    std::fs::create_dir(&to).unwrap();
    let mut said = Vec::new();
    let disk = SmallDisk::with_refused_name(&to, ODD);
    let (dir, report) = run_export(export_job(&backup, &to, None), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            said.push(message.clone());
        }
    })
    .unwrap();
    drop(disk);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        tree(&dir),
        [
            "Calendar/Home_.ics",
            "Contacts/Phone.vcf",
            "Messages/Ada_.html",
            "Messages/index.html",
            "Photos/DCIM/Trip_/1970-01/b_ (2).jpg",
            "Photos/DCIM/Trip_/1970-01/b_.jpg",
            "README.txt"
        ]
    );
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    // Nothing was written over the file that has this name on the phone.
    assert_eq!(read("Photos/DCIM/Trip_/1970-01/b_.jpg"), "b_");
    let index = read("Messages/index.html");
    let link = format!("<a href=\"Ada_.html\"><bdi>Ada{ODD}</bdi></a>");
    assert!(index.contains(&link), "{index}");
    let changed: Vec<_> = said.iter().filter(|s| s.contains(" → ")).collect();
    assert_eq!(changed.len(), 1, "once: {said:?}");
    for names in [
        format!("Calendar/Home{ODD}.ics → Home_.ics"),
        format!("Messages/Ada{ODD}.html → Ada_.html"),
        format!("Photos/DCIM/Trip{ODD} → Trip_"),
        format!("Photos/DCIM/Trip_/1970-01/b{ODD}.jpg → b_ (2).jpg"),
    ] {
        assert!(changed[0].contains(&names), "{names}: {changed:?}");
    }
    assert!(changed[0].starts_with("4 name(s)"), "{changed:?}");
    // Those files are there.
    let readme = read("README.txt");
    let (_, after) = readme.split_once("\nWhat to know:\n").expect(&readme);
    let (know, lacks) = after
        .split_once("\nWhat is not here:\n")
        .unwrap_or((after, ""));
    assert!(know.contains(changed[0].as_str()), "{readme}");
    assert!(!lacks.contains(" → "), "{readme}");
}

/// A plain name can be refused, too, whatever the reason. It costs nothing: neither the file nor
/// all messages or events.
#[test]
fn a_plain_name_that_the_drive_refuses_costs_nothing() {
    const LONG: &str = "a name of plain letters that is too long for this drive";
    let dev = FakeDevice::android(34);
    for name in ["a", LONG] {
        dev.put_file(&format!("{R}/DCIM/{LONG}/{name}.jpg"), name.as_bytes(), 1);
    }
    let kind = |k: &str| format!("vnd.android.cursor.item/{k}");
    let ada = json!({"account_type": null, "starred": 0, "groups": [], "data": [
        {"mimetype": kind("name"), "data1": LONG, "data2": LONG},
        {"mimetype": kind("phone_v2"), "data1": "+491705551234", "data2": 2},
    ]});
    let calendar = json!({
        "account_type": "LOCAL", "calendar_displayName": LONG,
        "calendar_timezone": "Europe/Berlin",
    });
    let day = json!({
        "_id": 1, "title": "All day", "start": {"text": "20260501"},
        "end": {"text": "20260502"}, "reminders": [], "guests": [],
    });
    dev.set_phone_data(PhoneData {
        contacts: vec![(ada, Vec::new())],
        sms: vec![
            json!({"address": "+491705551234", "date": 1000, "type": 1, "read": 1, "body": "hello"}),
        ],
        calendars: vec![(calendar, vec![day])],
        ..PhoneData::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let to = tmp.path().join("out");
    std::fs::create_dir(&to).unwrap();
    // The folder of the export has 40 bytes.
    let disk = SmallDisk::with_longest_name(&to, 45);
    let (dir, report) = export(&backup, &to, None);
    drop(disk);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        tree(&dir),
        [
            "Calendar/file.ics",
            "Contacts/Phone.vcf",
            "Messages/file.html",
            "Messages/index.html",
            "Photos/DCIM/folder/1970-01/a.jpg",
            "Photos/DCIM/folder/1970-01/file.jpg",
            "README.txt"
        ]
    );
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("Photos/DCIM/folder/1970-01/file.jpg"), LONG);
    let link = format!("<a href=\"file.html\"><bdi>{LONG}</bdi></a>");
    assert!(read("Messages/index.html").contains(&link));
    let changed = format!("Messages/{LONG}.html → file.html");
    assert!(read("README.txt").contains(&changed));
}

/// A drive that takes a file under no name at all: that costs only this file.
#[test]
fn a_file_that_the_drive_takes_under_no_name_costs_only_itself() {
    let dev = FakeDevice::android(34);
    for name in ["a.jpg", "b.jpg", "c.mp4", "d.mp4"] {
        dev.put_file(&format!("{R}/DCIM/Camera/{name}"), b"x", 1);
    }
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let to = tmp.path().join("out");
    std::fs::create_dir(&to).unwrap();
    let disk = SmallDisk::with_refused_name(&to, ".mp4");
    let (dir, report) = export(&backup, &to, None);
    drop(disk);
    assert_eq!(report.exit_code(), 2, "{report:?}");
    let says = says(&report, "photos:DCIM");
    assert!(
        says.contains("2 file(s) have a name or a path that this drive does not take")
            && says.contains("(DCIM/Camera/c.mp4, DCIM/Camera/d.mp4)")
            && says.contains("the rest was exported: 2 file(s)"),
        "{says}"
    );
    assert_eq!(
        tree(&dir),
        [
            "Photos/DCIM/Camera/1970-01/a.jpg",
            "Photos/DCIM/Camera/1970-01/b.jpg",
            "README.txt"
        ]
    );
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(readme.contains("DCIM/Camera/c.mp4"), "{readme}");
}

/// eCryptfs, in some encrypted folders of a NAS, takes names of up to 143 bytes: a long download
/// and a calendar with a long name still come out, with shorter names.
#[test]
fn a_plain_name_that_is_too_long_for_the_drive_is_made_shorter() {
    let dev = FakeDevice::android(34);
    let (file, title) = ("x".repeat(180), "c".repeat(150));
    dev.put_file(&format!("{R}/Download/{file}.pdf"), b"pdf", 1);
    let calendar = json!({
        "account_type": "LOCAL", "calendar_displayName": title,
        "calendar_timezone": "Europe/Berlin",
    });
    let day = json!({
        "_id": 1, "title": "All day", "start": {"text": "20260501"},
        "end": {"text": "20260502"}, "reminders": [], "guests": [],
    });
    dev.set_phone_data(PhoneData {
        calendars: vec![(calendar, vec![day])],
        ..PhoneData::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let to = tmp.path().join("out");
    std::fs::create_dir(&to).unwrap();
    let mut said = Vec::new();
    let disk = SmallDisk::with_longest_name(&to, 143);
    let (dir, report) = run_export(export_job(&backup, &to, None), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            said.push(message.clone());
        }
    })
    .unwrap();
    drop(disk);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let (short_file, short_title) = ("x".repeat(96), "c".repeat(96));
    assert_eq!(
        tree(&dir),
        [
            format!("Calendar/{short_title}.ics"),
            format!("Files/Download/{short_file}.pdf"),
            "README.txt".into()
        ]
    );
    let changed: Vec<_> = said.iter().filter(|s| s.contains(" → ")).collect();
    assert_eq!(changed.len(), 1, "once: {said:?}");
    for names in [
        format!("Calendar/{title}.ics → {short_title}.ics"),
        format!("Files/Download/{file}.pdf → {short_file}.pdf"),
    ] {
        assert!(changed[0].contains(&names), "{names}: {changed:?}");
    }
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(readme.contains(changed[0].as_str()), "{readme}");
}

/// A face shows this before the start: what can go, how much it is, and what stays.
#[test]
fn an_export_can_be_offered_before_it_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let offer = |backup: &Path| {
        let dir = BackupDir::open(backup, Some(Password::new("pw"))).unwrap();
        offer_export(&dir.manifest().unwrap(), &Incomplete::default()).unwrap()
    };
    let files = offer(&backup_of(
        &source_phone(),
        &tmp.path().join("files"),
        Some("pw"),
    ));
    let kinds: Vec<CategoryId> = files.kinds.iter().map(|k| k.category).collect();
    assert_eq!(kinds, [CategoryId::Photos, CategoryId::Files]);
    assert!(files.kinds.iter().all(|k| k.bytes > 0), "{files:?}");

    let people = offer(&people_backup(&tmp.path().join("people")));
    let contacts = people
        .kinds
        .iter()
        .find(|k| k.category == CategoryId::Contacts);
    assert!(contacts.unwrap().entries > 0, "{people:?}");

    let full = offer(&full_backup(&tmp.path().join("full")));
    let wifi = full.stays.iter().find(|(c, _)| *c == CategoryId::Wifi);
    assert!(wifi.unwrap().1.contains("passwords"), "{full:?}");
}

/// The file that is being written is finished; the next one is not begun. Without README.txt
/// nobody takes the folder for a whole export.
#[test]
fn an_export_stops_between_two_files() {
    let tmp = tempfile::tempdir().unwrap();
    let phone = source_phone();
    // Large enough for one event of its progress.
    phone.put_file(
        &format!("{R}/DCIM/Camera/b.jpg"),
        &[1; 2 << 20],
        1_600_000_000,
    );
    phone.put_file(&format!("{R}/DCIM/Camera/c.jpg"), b"jpeg-c", 1_600_000_000);
    let backup = backup_of(&phone, tmp.path(), None);
    let job = export_job(&backup, &tmp.path().join("out"), None);
    let stop = job.stop.clone();
    let mut sink = |e: &Event| {
        if matches!(e, Event::Progress { .. }) {
            stop.stop();
        }
    };
    let (dir, report) = run_export(job, &mut sink).unwrap();
    assert_eq!(
        tree(&dir),
        [
            "Photos/DCIM/Camera/2020-09/a.jpg",
            "Photos/DCIM/Camera/2020-09/b.jpg"
        ]
    );
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    assert_eq!(report.exit_code(), 1);
    assert_eq!(
        report.items.len(),
        2,
        "the files are named, too: {report:?}"
    );
}

/// The old phone may be gone: what is whole is worth having.
#[test]
fn a_damaged_part_costs_only_itself() {
    let dev = FakeDevice::android(34);
    dev.put_file(&format!("{R}/DCIM/a.jpg"), &noise(30_000), 1);
    dev.put_file(&format!("{R}/DCIM/b.jpg"), &noise(30_000), 1);
    let tmp = tempfile::tempdir().unwrap();
    let mut j = job(&dev, tmp.path());
    j.split_bytes = 20_000;
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let parts = BackupDir::open(&backup, None)
        .unwrap()
        .manifest()
        .unwrap()
        .parts;
    assert_eq!(parts.len(), 2, "{parts:?}");
    std::fs::write(backup.join(&parts[0].path), b"damaged").unwrap();
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(report.exit_code(), 2);
    let says = says(&report, "photos:DCIM");
    assert!(
        says.contains(&parts[0].path) && says.contains("1 file(s)"),
        "{says}"
    );
    assert_eq!(
        tree(&dir).len(),
        2,
        "one photo and README.txt: {:?}",
        tree(&dir)
    );
}

/// Its permissions are gone, for example after a copy as another user. That says nothing about the
/// folder of the export.
#[cfg(unix)]
#[test]
fn a_part_that_cannot_be_read_costs_only_its_item() {
    use std::os::unix::fs::PermissionsExt;
    let dev = FakeDevice::android(34);
    dev.put_file(&format!("{R}/DCIM/a.jpg"), b"x", 1);
    dev.put_file(&format!("{R}/Download/doc.pdf"), b"x", 1);
    dev.put_file(&format!("{R}/Music/song.mp3"), b"x", 1);
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let part = backup.join("media/DCIM.0001.tar.zst");
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&part).is_ok() {
        return; // root reads everything
    }
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(report.exit_code(), 2, "{report:?}");
    assert_eq!(report.stopped, None);
    let photos = says(&report, "photos:DCIM");
    assert!(
        photos.starts_with("FAILED: ") && !photos.contains("folder of the export"),
        "{photos}"
    );
    assert_eq!(says(&report, "files:Download"), "1 file(s), 0.0 MB");
    assert_eq!(says(&report, "files:Music"), "1 file(s), 0.0 MB");
    let there = tree(&dir);
    assert_eq!(
        there,
        [
            "Files/Download/doc.pdf",
            "Files/Music/song.mp3",
            "README.txt"
        ]
    );
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    assert!(!readme.contains("folder of the export"), "{readme}");
}

#[test]
fn a_full_disk_stops_it_and_leaves_no_readme() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = FakeDevice::android(34);
    dev.put_file(&format!("{R}/DCIM/a.jpg"), &noise(300_000), 1);
    dev.put_file(&format!("{R}/Download/b.pdf"), &noise(3000), 1);
    let backup = backup_of(&dev, tmp.path(), None);
    let to = tmp.path().join("out");
    std::fs::create_dir(&to).unwrap();
    let disk = SmallDisk::new(&to, 100_000);
    let (dir, report) = export(&backup, &to, None);
    drop(disk);
    assert_eq!(report.exit_code(), 1, "{report:?}");
    assert_eq!(tree(&dir), Vec::<String>::new());
}

/// A drive can turn read-only part-way, or lose its permissions. That is no name's fault, and
/// nothing after it can be written either.
#[test]
fn a_drive_that_cannot_be_written_to_any_more_stops_the_export() {
    for kind in [ErrorKind::ReadOnlyFilesystem, ErrorKind::PermissionDenied] {
        let dev = FakeDevice::android(34);
        dev.put_file(&format!("{R}/DCIM/a.jpg"), b"x", 1);
        dev.put_file(&format!("{R}/Download/doc.pdf"), b"x", 1);
        dev.put_file(&format!("{R}/Music/song.mp3"), b"x", 1);
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&dev, tmp.path(), None);
        let to = tmp.path().join("out");
        std::fs::create_dir(&to).unwrap();
        let disk = SmallDisk::new(&to, u64::MAX);
        let (dir, report) = run_export(export_job(&backup, &to, None), &mut |e: &Event| {
            if let Event::ItemFinished { report } = e
                && matches!(report.outcome, Outcome::Done { .. })
            {
                small_disk::refuse_all(kind);
            }
        })
        .unwrap();
        drop(disk);
        assert_eq!(report.exit_code(), 1, "{kind:?}: {report:?}");
        let why = report.stopped.clone().unwrap();
        assert!(
            why.starts_with("phonehop can no longer write into the folder of the export")
                && why.ends_with("then export again"),
            "{kind:?}: {why}"
        );
        let outcomes: Vec<String> = report
            .items
            .iter()
            .filter(|i| [CategoryId::Photos, CategoryId::Files].contains(&i.category))
            .map(|i| says(&report, &i.item))
            .collect();
        assert_eq!(
            outcomes,
            [
                "1 file(s), 0.0 MB".to_string(),
                format!("FAILED: {why}"),
                "skipped: the job stopped before this item".into(),
            ],
            "{kind:?}"
        );
        assert!(!dir.join("README.txt").exists());
    }
}

/// The last thing that an export writes is its README.txt.
#[test]
fn a_drive_that_turns_read_only_before_the_readme_stops_the_export() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let to = tmp.path().join("out");
    std::fs::create_dir(&to).unwrap();
    let disk = SmallDisk::new(&to, u64::MAX);
    let (dir, report) = run_export(export_job(&backup, &to, None), &mut |e: &Event| {
        if matches!(e, Event::ItemFinished { report } if report.item == "files:Download") {
            small_disk::refuse_all(ErrorKind::ReadOnlyFilesystem);
        }
    })
    .unwrap();
    drop(disk);
    assert_eq!(says(&report, "files:Download"), "1 file(s), 0.0 MB");
    let why = report.stopped.clone().unwrap_or_default();
    assert!(
        why.starts_with("phonehop can no longer write into the folder of the export"),
        "{report:?}"
    );
    assert_eq!(report.exit_code(), 1);
    assert!(!dir.join("README.txt").exists());
}

/// Those files are there.
#[test]
fn files_with_todays_date_are_not_listed_as_missing() {
    let dev = FakeDevice::android(34);
    // No drive takes this one.
    dev.put_file(&format!("{R}/Download/doc.pdf"), b"x", u64::MAX);
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&dev, tmp.path(), None);
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(says(&report, "files:Download"), "1 file(s), 0.0 MB");
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    let (_, to_know) = readme.split_once("What to know:").unwrap_or_default();
    let (to_know, _) = to_know
        .split_once("What is not here:")
        .unwrap_or((to_know, ""));
    assert!(to_know.contains("1 file(s) have today's date"), "{readme}");
}

#[test]
fn too_little_room_is_found_before_anything_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let mut j = export_job(&backup, &tmp.path().join("out"), None);
    j.free_space = |_| Ok(1000);
    let result = run_export(j, &mut |_: &Event| {});
    assert!(matches!(result, Err(Error::NoSpace { .. })), "{result:?}");
    assert_eq!(tree(&tmp.path().join("out")), Vec::<String>::new());
}

#[test]
fn an_export_does_not_go_into_the_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    // A folder that is not there yet is made, so `..` after it leads back.
    let around = tmp.path().join("missing/..");
    let around = around.join(backup.file_name().unwrap()).join("new");
    for to in [
        backup.clone(),
        backup.join("media"),
        backup.join("new"),
        around,
    ] {
        let result = run_export(export_job(&backup, &to, None), &mut |_: &Event| {});
        assert!(matches!(result, Err(Error::Usage(_))), "{result:?}");
    }
    assert!(!backup.join("new").exists());
}

/// A video that was too large when the backup was made: its folder is not in the backup.
#[test]
fn what_the_backup_lacks_is_said() {
    let dev = FakeDevice::android(34);
    dev.put_file(&format!("{R}/DCIM/big.mp4"), &noise(300_000), 1);
    dev.put_file(&format!("{R}/Download/doc.pdf"), &noise(3000), 1);
    let tmp = tempfile::tempdir().unwrap();
    let mut j = job(&dev, tmp.path());
    j.split_bytes = 5000;
    j.space_reserve = 0;
    let disk = SmallDisk::with_largest_file(tmp.path(), 10_000, ErrorKind::FileTooLarge);
    let (backup, made) = run_backup(j, &mut |_: &Event| {}).unwrap();
    drop(disk);
    assert_eq!(made.exit_code(), 2, "{made:?}");
    let mut said = Vec::new();
    let job = export_job(&backup, &tmp.path().join("out"), None);
    let (_, report) = run_export(job, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            said.push(message.clone());
        }
    })
    .unwrap();
    assert!(said.iter().any(|s| s.contains("incomplete")), "{said:?}");
    let photos = says(&report, "photos:DCIM");
    assert!(
        photos.starts_with("skipped: not in this backup"),
        "{photos}"
    );
    assert_eq!(says(&report, "files:Download"), "1 file(s), 0.0 MB");
}

/// The terminal is closed long before somebody opens the folder again.
#[test]
fn the_readme_says_what_the_terminal_said() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    std::fs::remove_file(backup.join("report.json.age")).unwrap();
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let parts = dir.manifest().unwrap().parts;
    let contacts = parts.iter().find(|p| p.category == CategoryId::Contacts);
    std::fs::write(backup.join(&contacts.unwrap().path), b"damaged").unwrap();
    let mut said = Vec::new();
    let job = export_job(&backup, &tmp.path().join("out"), Some("pw"));
    let (dir, _) = run_export(job, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            said.push(message.clone());
        }
    })
    .unwrap();
    assert_eq!(said.len(), 2, "interrupted, and no names: {said:?}");
    let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
    let (_, lacks) = readme.split_once("What is not here:").unwrap();
    for sentence in &said {
        assert!(lacks.contains(sentence.as_str()), "{sentence}: {readme}");
    }
    assert!(said[0].contains("interrupted"), "{said:?}");
    assert!(!dir.join("Contacts").exists());
    assert!(!readme.contains("Contacts/"), "nothing is there: {readme}");
    assert!(readme.contains("Calls.html  "), "{readme}");
}

/// A backup of contacts, calls, calendar and messages only.
fn people_backup(dest: &Path) -> PathBuf {
    let dev = people_phone();
    let mut j = job(&dev, dest);
    j.only = Some(CategoryId::PHONE_DATA.to_vec());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    run_backup(j, &mut |_: &Event| {}).unwrap().0
}

fn export_only(backup: &Path, to: &Path, only: &[CategoryId]) -> (PathBuf, Report) {
    let mut j = export_job(backup, to, Some("pw"));
    j.only = Some(only.to_vec());
    run_export(j, &mut |_: &Event| {}).unwrap()
}

#[test]
fn contacts_by_account_and_one_file_for_each_calendar() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    let only = [CategoryId::Contacts, CategoryId::Calendar];
    let (dir, report) = export_only(&backup, &tmp.path().join("out"), &only);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(
        tree(&dir),
        [
            "Calendar/Home.ics",
            "Contacts/Phone.vcf",
            "Contacts/com.google.vcf",
            "README.txt"
        ]
    );
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let phone = read("Contacts/Phone.vcf");
    assert!(
        phone.contains("FN:Ada\r\n") && phone.contains("FN:Bob\r\n"),
        "{phone}"
    );
    assert!(phone.starts_with("BEGIN:VCARD\r\n") && phone.ends_with("END:VCARD\r\n"));
    assert!(!phone.contains("Cem"), "{phone}");
    assert!(read("Contacts/com.google.vcf").contains("FN:Cem\r\n"));
    assert!(read("Calendar/Home.ics").contains("SUMMARY:All day\r\n"));
    assert_eq!(says(&report, "contacts"), "3 contacts");
    assert_eq!(says(&report, "calendar"), "1 event");
}

/// There can be hundreds of thousands: nobody waits for the last. No half page stays.
#[test]
fn an_export_stops_between_two_messages_and_two_conversations() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    // After the fourth, the last, the pages come.
    for at in 1..=4 {
        let to = tmp.path().join(format!("out{at}"));
        let mut job = export_job(&backup, &to, Some("pw"));
        job.only = Some(vec![CategoryId::Messages]);
        let stop = job.stop.clone();
        let mut last = 0;
        let mut sink = |e: &Event| {
            if let Event::Counted { done, .. } = e {
                last = *done;
                if *done == at {
                    stop.stop();
                }
            }
        };
        let (dir, report) = run_export(job, &mut sink).unwrap();
        assert_eq!(last, at);
        assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
        assert_eq!(says(&report, "messages"), "FAILED: stopped by you");
        let pages = tree(&dir).into_iter().filter(|f| f.ends_with(".html"));
        assert_eq!(pages.count(), 0);
    }
}

/// Contacts and calls are not files: the stop counts once the kind that is being written is
/// whole.
#[test]
fn an_export_stops_between_two_kinds_of_data() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    let mut job = export_job(&backup, &tmp.path().join("out"), Some("pw"));
    job.only = Some(vec![CategoryId::Contacts, CategoryId::Calls]);
    let stop = job.stop.clone();
    let mut sink = |e: &Event| {
        if matches!(e, Event::ItemStarted { .. }) {
            stop.stop();
        }
    };
    let (dir, report) = run_export(job, &mut sink).unwrap();
    assert_eq!(
        tree(&dir),
        ["Contacts/Phone.vcf", "Contacts/com.google.vcf"]
    );
    assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
    assert_eq!(says(&report, "contacts"), "3 contacts");
    assert!(
        says(&report, "calls").starts_with("skipped: "),
        "{report:?}"
    );
}

/// Names come from the backup's contacts, also when only calls are exported.
#[test]
fn the_call_history_is_a_page_with_names() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    let (dir, report) = export_only(&backup, &tmp.path().join("out"), &[CategoryId::Calls]);
    assert_eq!(says(&report, "calls"), "2 calls");
    assert_eq!(tree(&dir), ["Calls.html", "README.txt"]);
    let page = std::fs::read_to_string(dir.join("Calls.html")).unwrap();
    assert_eq!(page.matches("<bdi>Ada</bdi>").count(), 2, "{page}");
    let (missed, incoming) = (page.find("Missed").unwrap(), page.find("Incoming").unwrap());
    assert!(missed < incoming, "the newest first: {page}");
}

#[test]
fn damaged_contacts_cost_the_calls_only_their_names() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let parts = dir.manifest().unwrap().parts;
    let contacts = parts.iter().find(|p| p.category == CategoryId::Contacts);
    std::fs::write(backup.join(&contacts.unwrap().path), b"damaged").unwrap();
    let mut job = export_job(&backup, &tmp.path().join("out"), Some("pw"));
    job.only = Some(vec![CategoryId::Calls]);
    let mut said = Vec::new();
    let (dir, report) = run_export(job, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            said.push(message.clone());
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(said.iter().any(|s| s.contains("contacts")), "{said:?}");
    let page = std::fs::read_to_string(dir.join("Calls.html")).unwrap();
    assert_eq!(page.matches("+491705551234").count(), 2, "{page}");
}

#[test]
fn messages_are_pages_with_their_pictures() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = people_backup(tmp.path());
    let (dir, report) = export(&backup, &tmp.path().join("out"), Some("pw"));
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(says(&report, "messages"), "4 messages");
    assert_eq!(
        tree(&dir),
        [
            "Calendar/Home.ics",
            "Calls.html",
            "Contacts/Phone.vcf",
            "Contacts/com.google.vcf",
            "Messages/Ada.html",
            "Messages/files/000001-1.jpg",
            "Messages/index.html",
            "README.txt"
        ]
    );
    let picture = std::fs::read(dir.join("Messages/files/000001-1.jpg")).unwrap();
    assert_eq!(picture, b"jpeg-1");
    let page = std::fs::read_to_string(dir.join("Messages/Ada.html")).unwrap();
    let at = |what: &str| page.find(what).unwrap_or_else(|| panic!("{what}: {page}"));
    assert!(
        at("hello") < at("see you") && at("see you") < at("look"),
        "{page}"
    );
    assert!(page.contains("src=\"files/000001-1.jpg\""), "{page}");
    let index = std::fs::read_to_string(dir.join("Messages/index.html")).unwrap();
    assert!(
        index.contains("<a href=\"Ada.html\"><bdi>Ada</bdi></a></td><td>4</td><td>1970-01-01</td>"),
        "{index}"
    );
    // Its days are those of a time zone.
    assert!(index.contains("Times: this computer"), "{index}");
}

/// Google Messages lists an RCS group under its own name. Its sent messages list the people,
/// its received ones the owner among them. All of them stand on one page: named after the
/// people when the backup tells the owner, and with the owner when nothing does. An ordinary
/// group of the same people is the same conversation.
#[test]
fn an_rcs_group_is_one_page() {
    for (owner, title, messages) in [
        (OwnerFrom::Sim, format!("{ADA}, {BO}"), 2),
        (OwnerFrom::Group, format!("{ADA}, {BO}"), 3),
        (OwnerFrom::Nothing, format!("{ADA}, {BO}, {OWN}"), 2),
    ] {
        let dev = rcs_group_phone(owner);
        let tmp = tempfile::tempdir().unwrap();
        let mut j = job(&dev, tmp.path());
        j.only = Some(vec![CategoryId::Messages]);
        let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
        let (dir, report) = export(&backup, &tmp.path().join("out"), None);
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let page = format!("Messages/{title}.html");
        let files = [page.as_str(), "Messages/index.html", "README.txt"];
        assert_eq!(tree(&dir), files, "{owner:?}");
        let index = std::fs::read_to_string(dir.join("Messages/index.html")).unwrap();
        let count = format!("</a></td><td>{messages}</td>");
        assert!(index.contains(&count), "{owner:?}: {index}");
    }
}

/// The number of a SIM that is in the phone no more can be somebody else's by now. Bo has it: the
/// group's page names Bo, who also has a page of their own.
#[test]
fn a_page_names_who_has_the_number_of_a_former_sim() {
    let dev = phone_with_a_former_sim(Some(-1));
    let tmp = tempfile::tempdir().unwrap();
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Messages]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let group = format!("Messages/{ADA}, {BO}.html");
    let alone = format!("Messages/{BO}.html");
    let files = [&*group, &*alone, "Messages/index.html", "README.txt"];
    assert_eq!(tree(&dir), files);
}

/// A long conversation is cut into pages that name each other. A person called "index" or "Ada"
/// twice costs nobody a page.
#[test]
fn many_messages_and_awkward_names() {
    let dev = FakeDevice::android(34);
    let sms = |n: u64, from: &str| serde_json::json!({"address": from, "date": n * 1000, "type": 1, "read": 1, "body": format!("m{n}")});
    let mut texts: Vec<_> = (0..5001).map(|n| sms(n, "index")).collect();
    texts.push(sms(9000, "a/b"));
    dev.set_phone_data(PhoneData {
        sms: texts,
        ..PhoneData::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Messages]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(says(&report, "messages"), "5002 messages");
    assert_eq!(
        tree(&dir),
        [
            "Messages/a_b.html",
            "Messages/index (2).html",
            "Messages/index - page 2.html",
            "Messages/index.html",
            "README.txt"
        ]
    );
    let read = |name: &str| std::fs::read_to_string(dir.join("Messages").join(name)).unwrap();
    assert_eq!(read("index (2).html").matches("<li class=").count(), 5000);
    assert_eq!(read("index - page 2.html").matches("<li class=").count(), 1);
    assert!(read("index (2).html").contains("href=\"index%20-%20page%202.html\""));
    assert!(read("index.html").contains("href=\"index%20%282%29.html\""));
}

/// Two people with one name, or one with two numbers, are two rows of the index: each says its
/// number.
#[test]
fn two_people_with_one_name_are_told_apart_in_the_index() {
    let dev = FakeDevice::android(34);
    let kind = |k: &str| format!("vnd.android.cursor.item/{k}");
    let person = |name: &str, number: &str| {
        let card = json!({"account_type": null, "starred": 0, "groups": [], "data": [
            {"mimetype": kind("name"), "data1": name, "data2": name},
            {"mimetype": kind("phone_v2"), "data1": number, "data2": 2},
        ]});
        (card, Vec::new())
    };
    let numbers = [
        "+491705551234",
        "+491605559876",
        "+4915112345678",
        "+4915212345678",
        "+4917612345678",
    ];
    let sms = |n: usize| json!({"address": numbers[n], "date": (n + 1) * 1000, "type": 1, "read": 1, "body": "hi"});
    dev.set_phone_data(PhoneData {
        contacts: vec![
            person("Ada", numbers[0]),
            person("Ada", numbers[1]),
            person("Jos\u{e9}", numbers[2]),
            // The same name in other characters: it looks the same.
            person("Jose\u{301}", numbers[3]),
            person("Bob", numbers[4]),
        ],
        sms: (0..5).map(sms).collect(),
        ..PhoneData::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Contacts, CategoryId::Messages]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let (dir, report) = export(&backup, &tmp.path().join("out"), None);
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let index = std::fs::read_to_string(dir.join("Messages/index.html")).unwrap();
    for (page, title, number) in [
        ("Ada.html", "Ada", numbers[0]),
        ("Ada%20%282%29.html", "Ada", numbers[1]),
        ("Jos%C3%A9.html", "Jos\u{e9}", numbers[2]),
        ("Jos%C3%A9%20%282%29.html", "Jose\u{301}", numbers[3]),
    ] {
        let row = format!(
            "<a href=\"{page}\"><bdi>{title}</bdi></a> <span class=\"note\"><bdi>{number}</bdi></span></td>"
        );
        assert!(index.contains(&row), "{row}: {index}");
    }
    assert!(index.contains("<bdi>Bob</bdi></a></td>"), "{index}");
}

/// Nobody sees the hidden character, so the rows would look the same. Where the name is all that
/// a sender has, the note shows the character.
#[test]
fn a_hidden_character_in_a_name_is_told_apart_in_the_index() {
    let dev = FakeDevice::android(34);
    let kind = |k: &str| format!("vnd.android.cursor.item/{k}");
    let person = |name: &str, number: &str| {
        let card = json!({"account_type": null, "starred": 0, "groups": [], "data": [
            {"mimetype": kind("name"), "data1": name, "data2": name},
            {"mimetype": kind("phone_v2"), "data1": number, "data2": 2},
        ]});
        (card, Vec::new())
    };
    let (one, other) = ("+491705551234", "+491605559876");
    let from = [one, other, "Bank", "Ban\u{200b}k"];
    let sms = |n: usize| json!({"address": from[n], "date": (n + 1) * 1000, "type": 1, "read": 1, "body": "hi"});
    dev.set_phone_data(PhoneData {
        contacts: vec![person("Ada", one), person("Ada\u{200b}", other)],
        sms: (0..4).map(sms).collect(),
        ..PhoneData::default()
    });
    let tmp = tempfile::tempdir().unwrap();
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Contacts, CategoryId::Messages]);
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let (dir, _) = export(&backup, &tmp.path().join("out"), None);
    let index = std::fs::read_to_string(dir.join("Messages/index.html")).unwrap();
    for (title, note) in [
        ("Ada", one),
        ("Ada\u{200b}", other),
        ("Bank", "Bank"),
        ("Ban\u{200b}k", "Ban&lt;U+200B&gt;k"),
    ] {
        let row =
            format!("<bdi>{title}</bdi></a> <span class=\"note\"><bdi>{note}</bdi></span></td>");
        assert!(index.contains(&row), "{row:?}: {index:?}");
    }
}

/// A picture and its message can be in two parts of the backup, and either can be damaged.
#[test]
fn a_picture_and_its_message_do_not_need_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = people_phone();
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Messages]);
    j.split_bytes = 1;
    let backup = run_backup(j, &mut |_: &Event| {}).unwrap().0;
    let dir = BackupDir::open(&backup, None).unwrap();
    let parts = dir.manifest().unwrap().parts;
    assert_eq!(parts.len(), 3, "texts, message, picture: {parts:?}");
    let without = |n: usize| {
        let path = backup.join(&parts[n].path);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"damaged").unwrap();
        let (dir, report) = export(&backup, &tmp.path().join("out"), None);
        std::fs::write(&path, whole).unwrap();
        assert_eq!(report.exit_code(), 2, "{report:?}");
        // Without contacts it has the number as its name.
        let page = std::fs::read_to_string(dir.join("Messages/+491705551234.html"));
        (tree(&dir), report, page.unwrap())
    };
    let picture = "Messages/files/000001-1.jpg".to_string();
    let (files, report, page) = without(1);
    assert!(files.contains(&picture), "{files:?}");
    assert!(
        says(&report, "messages").contains("3 messages"),
        "{report:?}"
    );
    assert!(!page.contains("<img"), "{page}");
    let warnings = &report.items[0].warnings;
    assert!(warnings[0].starts_with("1 attachment(s)"), "{warnings:?}");
    let (files, report, page) = without(2);
    assert!(!files.contains(&picture), "{files:?}");
    assert!(
        says(&report, "messages").contains("4 messages"),
        "{report:?}"
    );
    assert!(
        page.contains("An attachment is not in the backup."),
        "{page}"
    );
}
