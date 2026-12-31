//! Backups of an iPhone on the command line.
#![cfg(feature = "fake")]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use phonehop_core::iphone::CAMERA_ROLL;
use phonehop_core::iphone::made_up::iphone;
use support::*;

fn made(dir: &Path, name: &str, password: Option<&str>) -> PathBuf {
    let folder = dir.join(name);
    std::fs::create_dir(&folder).unwrap();
    iphone(3, 0).password(password).write(&folder);
    folder
}

fn run(args: &[&str], folder: &Path) -> Output {
    within_time(bin().args(args).arg(folder))
}

fn restore<'a>(cmd: &'a mut Command, backup: &Path, phone: &Path) -> &'a mut Command {
    fake(cmd, phone)
        .args(["--json", "restore", "--yes"])
        .arg(backup)
}

#[test]
fn the_list_says_what_each_backup_is() {
    let tmp = tempfile::tempdir().unwrap();
    made(tmp.path(), "one", None);
    made(tmp.path(), "two", Some("pw"));
    let o = run(&["iphone"], tmp.path());
    let said = text(&o);
    assert!(o.status.success(), "{said}");
    assert_eq!(said.matches("iPhone 8 · iOS 18.5 · 2026-12-29").count(), 2);
    assert!(
        said.contains("not encrypted") && said.contains("two"),
        "{said}"
    );

    let v = json(&run(&["--json", "iphone"], tmp.path()));
    let all = v["backups"].as_array().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0]["model"], "iPhone 8");
    assert_eq!(all[0]["ios"], "18.5");
    assert_eq!(all[0]["finished"], true);
    assert_eq!(all[0]["made_at"], "2026-12-29T08:00:00Z");
    let encrypted: Vec<_> = all.iter().map(|b| b["encrypted"].clone()).collect();
    assert_eq!(encrypted, [false, true]);
    assert!(all[1]["folder"].as_str().unwrap().ends_with("two"));

    let none = tempfile::tempdir().unwrap();
    let o = run(&["iphone"], none.path());
    assert!(o.status.success());
    assert!(text(&o).contains("Encrypt local backup"), "{}", text(&o));
}

/// One that cannot be read is there all the same: "No iPhone backups here" would be wrong.
#[test]
fn the_list_names_the_backups_that_cannot_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    // Where Finder and iTunes keep them; Linux has no such folder.
    let place = match cfg!(windows) {
        true => "Apple Computer/MobileSync/Backup",
        false => "Library/Application Support/MobileSync/Backup",
    };
    let all = tmp.path().join(place);
    std::fs::create_dir_all(&all).unwrap();
    let old = made(&all, "old", None);
    std::fs::rename(old.join("Manifest.db"), old.join("Manifest.mbdb")).unwrap();
    let too_old = "from iOS 9 or older, which phonehop cannot read";
    let none = "phonehop cannot read any of the iPhone backups here.";

    let said = text(&run(&["iphone"], &all));
    for part in [
        none,
        too_old,
        "iPhone 8 · 2026-12-29",
        "Encrypt local backup",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("No iPhone backups here"), "{said}");

    let damaged = made(&all, "damaged", None);
    std::fs::write(damaged.join("Manifest.plist"), b"no").unwrap();
    made(&all, "good", None);
    let home = |json: &[&str]| {
        let mut c = bin();
        c.args(json).arg("iphone").env("HOME", tmp.path());
        let o = within_time(c.env("APPDATA", tmp.path()).env("USERPROFILE", tmp.path()));
        assert!(o.status.success(), "{}", text(&o));
        o
    };
    let mut lists = vec![run(&["iphone"], &all)];
    if cfg!(any(windows, target_os = "macos")) {
        lists.push(home(&[]));
    }
    for said in lists.iter().map(text) {
        for part in ["iOS 18.5", "good", too_old, "old", " · damaged"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(!said.contains(none), "{said}");
    }

    let v = json(&run(&["--json", "iphone"], &all));
    assert_eq!(v["backups"].as_array().unwrap().len(), 1);
    assert_eq!(v["more_folders"], false);
    let unreadable = v["unreadable"].as_array().unwrap();
    let reasons: Vec<_> = unreadable.iter().map(|u| u["reason"].clone()).collect();
    assert_eq!(reasons, ["damaged", too_old]);
    assert_eq!(unreadable[0]["model"], "iPhone 8");
    assert_eq!(unreadable[0]["made_at"], "2026-12-29T08:00:00Z");
    assert!(unreadable[1]["folder"].as_str().unwrap().ends_with("old"));
}

/// One damaged backup must not hide those beside it, whatever it lacks.
#[test]
fn a_copy_that_broke_off_is_listed_beside_the_good_one() {
    let tmp = tempfile::tempdir().unwrap();
    made(tmp.path(), "good", None);
    let hurt = made(tmp.path(), "hurt", None);
    std::fs::write(hurt.join("Manifest.plist"), b"bplist00 no").unwrap();
    for name in ["Info.plist", "Status.plist"] {
        std::fs::remove_file(hurt.join(name)).unwrap();
    }
    let o = run(&["iphone"], tmp.path());
    let said = text(&o);
    assert!(o.status.success(), "{said}");
    for part in [
        "iPhone 8 · iOS 18.5",
        "good",
        "iPhone · made at an unknown time · damaged",
        "hurt",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let v = json(&run(&["--json", "iphone"], tmp.path()));
    assert_eq!(v["backups"].as_array().unwrap().len(), 1);
    assert_eq!(v["unreadable"][0]["reason"], "damaged");
}

#[test]
fn a_huge_folder_says_that_the_rest_was_not_searched() {
    let tmp = tempfile::tempdir().unwrap();
    for i in 0..=2000 {
        std::fs::create_dir(tmp.path().join(i.to_string())).unwrap();
    }
    let rest =
        "More than 2,000 folders are here. phonehop searched 2,000 of them and not the rest.";
    assert!(text(&run(&["iphone"], tmp.path())).contains(rest));
    assert_eq!(
        json(&run(&["--json", "iphone"], tmp.path()))["more_folders"],
        true
    );
    let o = run(&["inspect"], tmp.path());
    assert!(
        !o.status.success() && text(&o).contains(rest),
        "{}",
        text(&o)
    );
}

#[test]
fn a_restore_brings_what_the_iphone_has() {
    let tmp = tempfile::tempdir().unwrap();
    let phone = phone_dir();
    let backup = made(tmp.path(), "one", Some("pw"));
    let mut c = bin();
    c.env("PHONEHOP_PASSWORD", "pw");
    let o = within_time(restore(&mut c, &backup, phone.path()));
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let items = outcomes(&o);
    for item in ["contacts", "calls", "calendar", "messages", "photos:DCIM"] {
        assert_eq!(items[item], "done", "{items:?}");
    }
    assert!(text(&o).contains("turn off iMessage"), "{}", text(&o));
    assert!(!items.contains_key("apps"), "{items:?}");
}

/// The words for the password of an iPhone backup are its own, and no output repeats it.
#[test]
fn the_password_is_the_one_for_local_backups() {
    let tmp = tempfile::tempdir().unwrap();
    let phone = phone_dir();
    let locked = made(tmp.path(), "locked", Some("s3cret"));
    let open = made(tmp.path(), "open", None);

    let mut c = bin();
    c.env("PHONEHOP_PASSWORD", "wr0ng");
    let wrong = within_time(restore(&mut c, &locked, phone.path()));
    let said = text(&wrong);
    assert_ne!(wrong.status.code(), Some(0));
    assert!(said.contains("wrong password"), "{said}");
    assert!(said.contains("Encrypt local backup"), "{said}");
    assert!(!said.contains("wr0ng"), "{said}");

    let o = within_time(answering(&["s3cret"]).arg("inspect").arg(&locked));
    let said = text(&o);
    assert!(o.status.success(), "{said}");
    assert!(said.contains("not the passcode"), "{said}");
    assert!(!said.contains("s3cret"), "{said}");

    let file = tmp.path().join("pw.txt");
    std::fs::write(&file, "pw").unwrap();
    let mut c = bin();
    let o = within_time(
        c.arg("inspect")
            .arg(&open)
            .arg("--password-file")
            .arg(&file),
    );
    assert_eq!(o.status.code(), Some(64));
    let said = text(&o);
    assert!(
        said.contains("iPhone") && said.contains("not encrypted"),
        "{said}"
    );
}

/// `ü` is one character, or a `u` and two dots: nobody sees which one the computer took that
/// made the backup.
#[test]
fn a_password_opens_an_iphone_backup_in_either_spelling() {
    let tmp = tempfile::tempdir().unwrap();
    let (one, two) = ("Gr\u{fc}n", "Gru\u{308}n");
    for (name, made_with, typed, opens) in [
        ("a", one, two, true),
        ("b", two, one, true),
        ("c", one, "Grun", false),
    ] {
        let backup = made(tmp.path(), name, Some(made_with));
        let mut c = bin();
        c.env("PHONEHOP_PASSWORD", typed).arg("inspect");
        let o = within_time(c.arg(&backup));
        assert_eq!(o.status.success(), opens, "{typed:?}: {}", text(&o));
    }
}

#[test]
fn inspect_shows_an_iphone_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = made(tmp.path(), "one", None);
    let said = text(&run(&["inspect"], &backup));
    for part in [
        "Backup of iPhone 8 · iOS 18.5",
        "3 contacts",
        "3 messages",
        "3 files",
        "1 photo in the Hidden album",
        "nothing that Android can use here",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let v = json(&run(&["--json", "inspect"], &backup));
    assert_eq!(v["iphone"]["model"], "iPhone 8");
    assert!(v.get("header").is_none());
    assert!(v["manifest"]["categories"].is_array());
}

#[test]
fn verify_is_for_the_backups_of_phonehop() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = made(tmp.path(), "one", Some("pw"));
    let o = run(&["verify"], &backup);
    assert_eq!(o.status.code(), Some(64));
    assert!(text(&o).contains("phonehop inspect"), "{}", text(&o));
}

#[test]
fn hidden_photos_are_a_choice() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = made(tmp.path(), "one", None);
    let export = |to: &str, more: &[&str]| {
        let to = tmp.path().join(to);
        let mut c = bin();
        c.arg("export").arg(&backup).arg("--to").arg(&to).args(more);
        let o = within_time(&mut c);
        assert!(o.status.success(), "{}", text(&o));
        only_entry(&to).join("Photos/Pictures").exists()
    };
    assert!(!export("without", &[]));
    assert!(export("with", &["--hidden-photos"]));
}

/// The library does not know what a choice is called here.
#[test]
fn the_option_for_hidden_photos_is_named_when_there_are_no_others() {
    let tmp = tempfile::tempdir().unwrap();
    let phone = phone_dir();
    let backup = tmp.path().join("one");
    std::fs::create_dir(&backup).unwrap();
    let sql = "CREATE TABLE ZASSET (ZDIRECTORY, ZFILENAME, ZHIDDEN);
               INSERT INTO ZASSET VALUES ('DCIM/100APPLE', 'IMG_0001.PNG', 1);";
    iphone(3, 0)
        .database(CAMERA_ROLL, "Media/PhotoData/Photos.sqlite", sql)
        .write(&backup);
    let hint = "1 photo of the Hidden album stays out; --hidden-photos copies it, too.";

    // Asked, and told without a question; not when photos are not wanted, or chosen.
    let told = |c: &mut Command, more: &[&str]| {
        let o = within_time(fake(c, phone.path()).arg("restore").arg(&backup).args(more));
        text(&o).contains(hint)
    };
    assert!(told(&mut answering(&["n"]), &[]));
    assert!(told(&mut bin(), &["--yes"]));
    assert!(told(&mut bin(), &["--yes", "--only", "photos"]));
    assert!(!told(&mut bin(), &["--yes", "--only", "contacts"]));
    assert!(!told(&mut bin(), &["--yes", "--hidden-photos"]));

    let export = |to: &str, more: &[&str]| {
        let mut c = bin();
        c.arg("export").arg(&backup).args(more);
        let o = within_time(c.arg("--to").arg(tmp.path().join(to)));
        text(&o)
    };
    assert!(export("all", &[]).contains(hint));
    let nothing = export("photos", &["--only", "photos"]);
    assert!(
        nothing.contains(hint) && nothing.contains("Nothing to export"),
        "{nothing}"
    );
    assert!(!export("chosen", &["--hidden-photos"]).contains(hint));
}
