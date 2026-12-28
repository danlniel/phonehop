//! `phonehop export` on the command line. It needs no phone.
#![cfg(feature = "fake")]

mod support;

use std::path::Path;
use std::process::Output;

use support::*;

fn export(backup: &Path, to: &Path, more: &[&str], password: Option<&str>) -> Output {
    let mut c = bin();
    c.env("TZ", "WIB-7");
    if let Some(password) = password {
        c.env("PHONEHOP_PASSWORD", password);
    }
    within_time(c.arg("export").arg(backup).arg("--to").arg(to).args(more))
}

#[test]
fn an_encrypted_backup_becomes_files_and_the_program_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), Some("pw"), false);
    let to = tmp.path().join("out");
    let out = export(&backup, &to, &[], Some("pw"));
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("Starting export of "), "{t}");
    // At the start, where it can still be stopped, and again at the end.
    let said = |what: &str| t.find(what).unwrap_or_else(|| panic!("{what}: {t}"));
    assert!(
        said("The export is not encrypted") < said("Summary:"),
        "{t}"
    );
    let dir = only_entry(&to);
    assert!(
        t.contains(&format!("Exported to: {} (not encrypted)", dir.display())),
        "{t}"
    );
    assert_eq!(
        std::fs::read(dir.join("Files/Download/doc.pdf")).unwrap(),
        b"pdf"
    );
    assert!(dir.join("Photos/DCIM/Camera").is_dir());
    assert!(dir.join("README.txt").is_file());
}

#[test]
fn exit_codes() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), Some("pw"), false);
    let to = tmp.path().join("out");
    let code = |more: &[&str], password| {
        let out = export(&backup, &to, more, password);
        (out.status.code(), text(&out))
    };
    let (wrong, t) = code(&[], Some("no"));
    assert_eq!(wrong, Some(1), "{t}");
    let (none, t) = code(&[], None);
    assert_eq!(none, Some(64), "{t}");
    let (wifi, t) = code(&["--only", "wifi"], Some("pw"));
    assert_eq!(wifi, Some(64), "{t}");
    assert!(t.contains("passwords"), "{t}");
    assert!(!to.exists(), "nothing was made");
    let inside = export(&backup, &backup.join("out"), &[], Some("pw"));
    assert_eq!(inside.status.code(), Some(64), "{}", text(&inside));
}

#[test]
fn a_damaged_part_is_exit_code_2_and_json_names_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), None, false);
    std::fs::write(backup.join("media/DCIM.0001.tar.zst"), b"damaged").unwrap();
    let to = tmp.path().join("out");
    let out = export(&backup, &to, &["--json"], None);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let outcomes = outcomes(&out);
    assert_eq!(outcomes["photos:DCIM"], "failed");
    assert_eq!(outcomes["files:Download"], "done");
    let events = events(&out);
    assert_eq!(events[0]["job"], "export");
    let last = events.last().unwrap();
    let dir = only_entry(&to);
    assert_eq!(last["export"], dir.display().to_string());
    assert!(last["backup"].is_null());
}

/// The word must not show up in the last event of the other jobs.
#[test]
fn a_backup_has_no_export_in_its_last_event() {
    let (tmp, phone) = (tempfile::tempdir().unwrap(), phone_dir());
    let mut c = bin();
    let args = ["--json", "backup", "--no-encrypt", "--to"];
    let out = fake(&mut c, phone.path())
        .args(args)
        .arg(tmp.path())
        .output()
        .unwrap();
    let last = events(&out).pop().unwrap();
    assert!(last.get("export").is_none(), "{last}");
}
