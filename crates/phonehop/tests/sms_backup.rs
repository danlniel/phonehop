//! Files of SMS Backup & Restore on the command line.
#![cfg(feature = "fake")]

mod support;

use std::path::{Path, PathBuf};
use std::process::Output;

use phonehop_core::sms_backup::made_up;
use support::*;

fn made(dir: &Path) -> PathBuf {
    let folder = dir.join("SMSBackupRestore");
    std::fs::create_dir(&folder).unwrap();
    made_up::write(&folder, 3, 2).unwrap();
    folder
}

fn run(args: &[&str], path: &Path) -> Output {
    within_time(bin().args(args).arg(path))
}

#[test]
fn inspect_says_what_is_in_the_files() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path());
    let draft = "<smses count='1'><sms address='5' date='1' type='3' body='secret words'/></smses>";
    std::fs::write(folder.join("sms-2.xml"), draft).unwrap();
    let o = run(&["inspect"], &folder);
    let said = text(&o);
    assert!(o.status.success(), "{said}");
    for part in [
        "3 files of SMS Backup & Restore, the newest made 2026-01-01T02:00:00Z",
        "sms-20260101020000.xml",
        "calls-20260101020000.xml",
        "5 messages",
        "3 calls",
        "1 message never sent",
        "SMS Backup & Restore keeps only messages and calls",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let only = said.matches("SMS Backup & Restore keeps only messages and calls");
    assert_eq!(only.count(), 1, "once, not for each other kind: {said}");
    assert!(!said.contains("Contacts"), "{said}");
    // Neither what somebody wrote nor to whom.
    assert!(
        !said.contains("secret words") && !said.contains("+1555"),
        "{said}"
    );

    let v = json(&run(&["--json", "inspect"], &folder));
    let files = v["sms_backup"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["name"], "calls-20260101020000.xml");
    assert_eq!(files[0]["holds"], "calls");
    assert_eq!(files[0]["count"], 3);
    assert_eq!(files[0]["made_at"], "2026-01-01T02:00:00Z");
    assert!(v["sms_backup"]["unreadable"].as_array().unwrap().is_empty());
    assert!(v["manifest"].is_object() && v["header"].is_null());
}

/// Of the two kinds that the app keeps, the one that these files lack has its own line.
#[test]
fn inspect_says_which_kind_the_files_lack() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path());
    let said = text(&run(&["inspect"], &folder.join("sms-20260101020000.xml")));
    let line = said.lines().find(|l| l.contains("None of these files"));
    assert!(line.is_some_and(|l| l.contains("Call")), "{said}");
    let only = said.matches("SMS Backup & Restore keeps only messages and calls");
    assert_eq!(only.count(), 1, "{said}");
}

#[test]
fn an_export_of_one_file() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path());
    let out = tmp.path().join("out");
    let mut c = bin();
    c.args(["export", "--to"])
        .arg(&out)
        .arg(folder.join("sms-20260101020000.xml"));
    let o = within_time(&mut c);
    let said = text(&o);
    assert_eq!(o.status.code(), Some(0), "{said}");
    assert!(said.contains("5 messages"), "{said}");
    let made = std::fs::read_dir(&out)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(made.join("Messages/index.html").is_file());
}

#[test]
fn what_does_not_fit_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path());
    let pw = tmp.path().join("pw");
    std::fs::write(&pw, "pw\n").unwrap();
    let with = |args: &[&str]| {
        let o = run(args, &folder);
        assert_eq!(o.status.code(), Some(64), "{}", text(&o));
        text(&o)
    };
    assert!(with(&["verify"]).contains("no checksums to verify"));
    let said = with(&["inspect", "--password-file", pw.to_str().unwrap()]);
    assert!(said.contains("have no password"), "{said}");
}

/// One for each night of years: the newest ones, and how many more there are.
#[test]
fn inspect_does_not_list_hundreds_of_files() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path());
    for n in 1..=19 {
        let name = folder.join(format!("calls-old-{n}.xml"));
        let xml = made_up::calls(3).replace("1767232800000", &n.to_string());
        std::fs::write(name, xml).unwrap();
    }
    let said = text(&run(&["inspect"], &folder));
    assert!(said.contains("21 files of SMS Backup & Restore"), "{said}");
    assert_eq!(said.matches(".xml ").count(), 20, "{said}");
    assert!(said.contains("\n  and 1 more\n"), "{said}");
    assert!(said.contains(" 3 calls\n"), "{said}");
}

/// Damage and other files stand beside the good ones, each with its name.
#[test]
fn inspect_names_what_may_be_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = made(tmp.path());
    let path = folder.join("sms-20260101020000.xml");
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() - 40]).unwrap();
    std::fs::write(folder.join("sms-old.xml.zip"), b"PK\x03\x04 not really").unwrap();
    let o = run(&["inspect"], &folder);
    let said = text(&o);
    assert!(o.status.success(), "{said}");
    let line = said.lines().find(|l| l.contains("may not hold everything"));
    let line = line.unwrap_or_else(|| panic!("{said}"));
    for part in [
        "sms-20260101020000.xml ends in the middle or is damaged",
        "sms-old.xml.zip: it is damaged",
    ] {
        assert!(line.contains(part), "{part}: {said}");
    }
    let v = json(&run(&["--json", "inspect"], &folder));
    assert_eq!(v["sms_backup"]["unreadable"][0]["name"], "sms-old.xml.zip");
    assert!(
        v["unfinished"]
            .as_str()
            .unwrap()
            .contains("ends in the middle")
    );
}

#[test]
fn a_restore_says_which_files_and_brings_them() {
    let tmp = tempfile::tempdir().unwrap();
    let (folder, phone) = (made(tmp.path()), phone_dir());
    let mut c = answering(&["n"]);
    let o = within_time(fake(&mut c, phone.path()).arg("restore").arg(&folder));
    let said = text(&o);
    let question =
        "Restore 2 files of SMS Backup & Restore, the newest made 2026-01-01T02:00:00Z to";
    assert!(said.contains(question), "{said}");
    let mut c = bin();
    let o = within_time(
        fake(&mut c, phone.path())
            .args(["restore", "--yes"])
            .arg(&folder),
    );
    let said = text(&o);
    assert_eq!(o.status.code(), Some(0), "{said}");
    assert!(
        said.contains("5 messages added") && said.contains("3 calls added"),
        "{said}"
    );
}

#[test]
fn the_help_of_restore_names_these_files() {
    let said = text(&within_time(bin().args(["restore", "--help"])));
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(said.contains("SMS Backup & Restore"), "{said}");
}
