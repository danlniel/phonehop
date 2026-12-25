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

/// With `--yes` nobody is asked, but what stays behind is said all the same, before the
/// move starts (spec §8.3).
#[test]
fn yes_still_says_first_what_stays_behind() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let o = transfer(old.path(), new.path())
        .args(["--from", "FAKE01", "--to", "FAKE02", "--yes"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let t = text(&o);
    let at = |s: &str| t.find(s).unwrap_or_else(|| panic!("no {s:?} in {t}"));
    let start = at("Starting transfer");
    for said in [
        "Not moved:",
        "neither is rooted",
        "does not copy contacts",
        "Apps come without their logins",
        "Don't open the moved apps until phonehop is done",
        "Keep the old phone",
    ] {
        assert!(at(said) < start, "{said:?} after the start: {t}");
    }
    assert!(!t.contains("Move from"), "{t}");
}

/// A kept copy without a password takes nothing that holds passwords or logins: app data,
/// Wi-Fi and device IDs stay behind, and nobody is asked to replace app data that does not
/// come.
#[test]
fn a_kept_copy_without_a_password_says_what_it_leaves_out() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let (extra, copies) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut c = answering(&["y", "n"]);
    rooted(&mut c, old.path(), extra.path());
    let o = c
        .env("PHONEHOP_FAKE_DEVICE_2", new.path())
        .env("PHONEHOP_FAKE_ROOT_2", "adbd")
        .args(["transfer", "--from", "FAKE01", "--to", "FAKE02"])
        .arg("--keep-copy")
        .arg(copies.path())
        .arg("--no-encrypt")
        .output()
        .unwrap();
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{t}");
    for category in [
        "App data (logins, chats, game saves)",
        "Wi-Fi networks",
        "Device ID",
    ] {
        let says = format!("{category}: Contains passwords and logins");
        assert!(t.contains(&says), "{says:?}: {t}");
    }
    assert!(!t.contains("Replace the app data"), "{t}");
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

/// `check --from A --to B`: what a move would copy, and nothing is moved.
#[test]
fn a_preview_moves_nothing() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let dump = tempfile::tempdir().unwrap();
    let mut c = bin();
    let o = two(&mut c, old.path(), new.path())
        .env("PHONEHOP_FAKE_DUMP_2", dump.path())
        .args(["check", "--from", "FAKE01", "--to", "FAKE02"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let t = text(&o);
    assert!(
        t.contains("Move from Google Pixel 7 (FAKE01) to Google Pixel 7 (FAKE02)"),
        "{t}"
    );
    assert!(
        t.contains("Photos & videos") && t.contains("neither is rooted"),
        "{t}"
    );
    assert!(t.contains("Nothing was moved"), "{t}");
    assert!(!dump.path().join("DCIM").exists());

    let mut c = bin();
    let o = two(&mut c, old.path(), new.path())
        .args(["check", "--from", "FAKE01", "--to", "FAKE02", "--json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let v = json(&o);
    let cats = v["categories"].as_array().unwrap();
    let photos = cats.iter().find(|c| c["category"] == "photos").unwrap();
    assert_eq!(photos["availability"]["state"], "available");
    assert!(photos["bytes"].as_u64().unwrap() >= 5000, "{photos}");
    assert_eq!(v["from"]["serial"], "FAKE01");
    assert_eq!(v["to"]["serial"], "FAKE02");
}

/// The command to paste is the preview's, not one that starts a move; and an option that the
/// preview does not have is not left out in silence.
#[test]
fn a_preview_with_a_mistake_says_how_to_ask_for_one() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let check = |args: &[&str]| {
        let mut c = bin();
        let c = two(&mut c, old.path(), new.path()).arg("check").args(args);
        let o = c.output().unwrap();
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", text(&o));
        text(&o)
    };
    let t = check(&["--to", "FAKE02"]);
    assert!(
        t.contains("phonehop check --from FAKE01 --to FAKE02"),
        "{t}"
    );
    assert!(!t.contains("phonehop transfer"), "{t}");
    let t = check(&["--from", "FAKE01", "--to", "FAKE02", "--apps"]);
    assert!(t.contains("--apps"), "{t}");
}

/// `restore --skip-folder`.
#[test]
fn a_restore_can_leave_a_folder_out() {
    let dir = tempfile::tempdir().unwrap();
    let backup = make_backup(dir.path(), None, false);
    let target = tempfile::tempdir().unwrap();
    let mut c = bin();
    let o = fake(&mut c, target.path())
        .arg("restore")
        .arg(&backup)
        .args(["--skip-folder", "Download", "--yes", "--json"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let done = outcomes(&o);
    assert_eq!(done["files:Download"], "skipped", "{done:?}");
    assert_eq!(done["photos:DCIM"], "done", "{done:?}");
}
