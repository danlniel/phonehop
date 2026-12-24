//! `phonehop transfer` with two fake phones: FAKE01 is the old one, FAKE02 the new one.
#![cfg(feature = "fake")]

mod support;

use std::path::Path;
use std::process::Command;

use support::*;

/// Both fake phones: `old` as FAKE01, `new` as FAKE02.
fn two<'a>(cmd: &'a mut Command, old: &Path, new: &Path) -> &'a mut Command {
    fake(cmd, old).env("PHONEHOP_FAKE_DEVICE_2", new)
}

fn transfer(old: &Path, new: &Path) -> Command {
    let mut c = bin();
    two(&mut c, old, new).arg("transfer");
    c
}

#[test]
fn both_phones_must_be_named() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let o = transfer(old.path(), new.path())
        .args(["--from", "FAKE01"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("FAKE01") && t.contains("FAKE02"), "{t}");
    assert!(
        t.contains("phonehop transfer --from FAKE01 --to FAKE02"),
        "{t}"
    );
}

#[test]
fn the_same_phone_twice_is_refused() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let o = transfer(old.path(), new.path())
        .args(["--from", "FAKE01", "--to", "FAKE01", "--yes"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", text(&o));
    assert!(text(&o).contains("same phone"), "{}", text(&o));
}

#[test]
fn photos_and_files_move_to_the_new_phone() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let dump = tempfile::tempdir().unwrap();
    let o = transfer(old.path(), new.path())
        .env("PHONEHOP_FAKE_DUMP_2", dump.path())
        .args(["--from", "FAKE01", "--to", "FAKE02", "--yes", "--json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let done = outcomes(&o);
    assert_eq!(done["photos:DCIM"], "done", "{done:?}");
    assert_eq!(done["files:Download"], "done", "{done:?}");
    let got = std::fs::read(dump.path().join("DCIM/Camera/a.jpg")).unwrap();
    assert_eq!(got, vec![1u8; 5000]);
    let last = events(&o).pop().unwrap();
    assert_eq!(last["report"]["job"], "transfer");
}

#[test]
fn an_app_moves_with_its_permission() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let extra = tempfile::tempdir().unwrap();
    let apps = extra.path().join("new-apps.json");
    let o = transfer(old.path(), new.path())
        .env("PHONEHOP_FAKE_APPS", apps_file(extra.path()))
        .env("PHONEHOP_FAKE_DUMP_APPS_2", &apps)
        .args(["--from", "FAKE01", "--to", "FAKE02", "--yes", "--json"])
        .args(["--only", "apps,permissions"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let moved: serde_json::Value = serde_json::from_slice(&std::fs::read(apps).unwrap()).unwrap();
    let chat = &moved[0];
    assert_eq!(chat["package"], CHAT);
    assert_eq!(chat["granted"][0], "android.permission.CAMERA");
}

#[test]
fn overwrite_in_a_script_needs_yes() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let o = transfer(old.path(), new.path())
        .args(["--from", "FAKE01", "--to", "FAKE02", "--overwrite"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", text(&o));
    assert!(text(&o).contains("--yes"), "{}", text(&o));
}

/// The question says what stays behind, before anything changes.
#[test]
fn the_question_says_what_stays_behind() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let dump = tempfile::tempdir().unwrap();
    let mut c = answering(&["n"]);
    let o = two(&mut c, old.path(), new.path())
        .env("PHONEHOP_FAKE_DUMP_2", dump.path())
        .args(["transfer", "--from", "FAKE01", "--to", "FAKE02"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let t = text(&o);
    assert!(t.contains("Move from"), "{t}");
    assert!(t.contains("does not copy contacts"), "{t}");
    assert!(
        t.contains("App data") && t.contains("neither is rooted"),
        "{t}"
    );
    assert!(t.contains("Keep the old phone"), "{t}");
    assert!(t.contains("Cancelled."), "{t}");
    assert!(!dump.path().join("DCIM").exists());
}

/// `--keep-copy`: a backup of the old phone, then a restore of it.
#[test]
fn a_kept_copy_is_a_backup_too() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let copies = tempfile::tempdir().unwrap();
    let o = transfer(old.path(), new.path())
        .args(["--from", "FAKE01", "--to", "FAKE02", "--yes", "--json"])
        .arg("--keep-copy")
        .arg(copies.path())
        .arg("--no-encrypt")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let finished: Vec<serde_json::Value> = events(&o)
        .into_iter()
        .filter(|e| e["event"] == "finished")
        .collect();
    assert_eq!(finished.len(), 2, "{}", text(&o));
    assert_eq!(finished[0]["report"]["job"], "backup");
    assert_eq!(finished[1]["report"]["job"], "restore");
    let backup = only_entry(copies.path());
    assert!(backup.join("report.json").exists());
}
