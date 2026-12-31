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

/// App data and device IDs replace what the new phone has, so a script needs `--yes` for
/// them. One that names them without it must see that they did not move (as contacts); one
/// that does not name them is fine; `--yes` moves them.
#[test]
fn app_data_and_device_ids_named_without_yes_fail() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let extra = tempfile::tempdir().unwrap();
    let moved = |args: &[&str]| {
        let mut c = bin();
        rooted(&mut c, old.path(), extra.path())
            .env("PHONEHOP_FAKE_DEVICE_2", new.path())
            .env("PHONEHOP_FAKE_ROOT_2", "adbd")
            .env("PHONEHOP_FAKE_APPS_2", two_apps_file(extra.path()))
            .args(["transfer", "--from", "FAKE01", "--to", "FAKE02", "--json"])
            .args(args);
        within_time(&mut c)
    };
    for (args, code, appdata, deviceid) in [
        (&["--only", "appdata,deviceid"][..], 2, "failed", "failed"),
        (&["--only", "appdata"], 2, "failed", ""),
        (&["--only", "deviceid"], 2, "", "failed"),
        (&["--only", "apps,appdata,deviceid"], 2, "failed", "failed"),
        // Device IDs come only when they are asked for.
        (&[], 0, "skipped", ""),
        (&["--yes", "--only", "appdata"], 0, "done", ""),
    ] {
        let out = moved(args);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {t}");
        let items = outcomes(&out);
        let of = |item: &str| items.get(item).map_or("", String::as_str);
        assert_eq!(of("appdata:com.example.chat"), appdata, "{args:?}: {t}");
        assert_eq!(of("deviceid"), deviceid, "{args:?}: {t}");
        if code == 2 {
            assert!(t.contains("needs confirmation (--yes)"), "{args:?}: {t}");
        }
    }
}

/// A phone that never says whether it is locked gets its time once, before the question. The
/// move, or the kept copy's backup and restore, then go by its storage at once: no second
/// wait, and the note that says so comes once, naming the phone.
#[test]
fn a_phone_that_does_not_say_its_lock_state_is_waited_for_once() {
    for (n, phone) in [("", "old phone"), ("_2", "new phone")] {
        for keep_copy in [false, true] {
            let (old, new) = (phone_dir(), phone_dir());
            let copy = tempfile::tempdir().unwrap();
            let mut c = transfer(old.path(), new.path());
            c.env(format!("PHONEHOP_FAKE_LOCK_UNCLEAR{n}"), "1")
                .env("PHONEHOP_TEST_WAIT_MS", "300")
                .env("PHONEHOP_TEST_WORK_FACTOR", "1")
                .args(["--from", "FAKE01", "--to", "FAKE02", "--yes", "--json"])
                .args(["--only", "photos"]);
            if keep_copy {
                c.arg("--keep-copy").arg(copy.path()).arg("--no-encrypt");
            }
            let out = within_time(&mut c);
            let case = format!("{phone}, keep_copy {keep_copy}");
            assert_eq!(out.status.code(), Some(0), "{case}: {}", text(&out));
            let notes: Vec<String> = events(&out)
                .into_iter()
                .filter(|e| e["event"] == "notice")
                .filter_map(|e| e["message"].as_str().map(str::to_string))
                .filter(|m| m.contains("lock state"))
                .collect();
            let want = format!("phonehop could not read the {phone}'s lock state");
            assert_eq!(notes.len(), 1, "{case}: {notes:#?}");
            assert!(notes[0].starts_with(&want), "{case}: {notes:#?}");
        }
    }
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
    assert!(t.contains("does not copy RCS chats"), "{t}");
    assert!(
        t.contains("App data") && t.contains("neither is rooted"),
        "{t}"
    );
    assert!(t.contains("Keep the old phone"), "{t}");
    assert!(t.contains("Cancelled."), "{t}");
    assert!(!dump.path().join("DCIM").exists());
}

/// With `--yes` nobody is asked, but what stays behind is said all the same, before the
/// move starts.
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
        "does not copy RCS chats",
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

/// The preview, as `phonehop check --from --to`, with the old phone as it is: restarted and
/// still locked (`looks` before its user unlocks it), or ready (None).
fn preview(old: &Path, new: &Path, locked_for: Option<&str>, json: bool) -> std::process::Output {
    let mut c = bin();
    two(&mut c, old, new).args(["check", "--from", "FAKE01", "--to", "FAKE02"]);
    if let Some(looks) = locked_for {
        c.env("PHONEHOP_FAKE_UNLOCKS_AFTER", looks);
    }
    if json {
        c.arg("--json");
    }
    c.output().unwrap()
}

fn line_with<'t>(t: &'t str, what: &str) -> &'t str {
    t.lines()
        .find(|l| l.contains(what))
        .unwrap_or_else(|| panic!("{what}: {t}"))
}

/// A restarted old phone shows none of its files until it is unlocked. The preview waits for
/// it as the move does, says why, and then shows what the move would copy.
#[test]
fn the_preview_waits_for_a_locked_phone() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let ready = text(&preview(old.path(), new.path(), None, false));
    let o = preview(old.path(), new.path(), Some("2"), false);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let t = text(&o);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Unlock it"),
        "{t}"
    );
    let photos = "Photos & videos";
    assert_eq!(line_with(&t, photos), line_with(&ready, photos), "{t}");

    // stdout stays JSON alone.
    let o = preview(old.path(), new.path(), Some("2"), true);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Unlock it"),
        "{}",
        text(&o)
    );
    let v = json(&o);
    let cats = v["categories"].as_array().unwrap();
    let photos = cats.iter().find(|c| c["category"] == "photos").unwrap();
    assert_eq!(photos["bytes"], 5120, "{v}");
    assert!(v["notices"].as_array().unwrap().is_empty(), "{v}");
}

/// The question names the size of the move: it waits for a locked phone, too.
#[test]
fn the_question_waits_for_a_locked_phone() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let ask = |locked_for: Option<&str>| {
        let mut c = answering(&["n"]);
        two(&mut c, old.path(), new.path())
            .args(["transfer", "--from", "FAKE01", "--to", "FAKE02"]);
        if let Some(looks) = locked_for {
            c.env("PHONEHOP_FAKE_UNLOCKS_AFTER", looks);
        }
        c.output().unwrap()
    };
    let ready = text(&ask(None));
    let o = ask(Some("2"));
    assert_eq!(o.status.code(), Some(1), "{}", text(&o));
    let t = text(&o);
    let waited = t.find("Unlock it").unwrap_or_else(|| panic!("{t}"));
    assert!(waited < t.find("Move from").unwrap(), "{t}");
    assert_eq!(
        line_with(&t, "Move from"),
        line_with(&ready, "Move from"),
        "{t}"
    );
}

/// Said where an old phone keeps its calls: when it is checked, and before it is asked whether to
/// move.
#[test]
fn an_old_phone_that_keeps_its_calls_has_another_way() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let way = "The app SMS Backup & Restore can save";
    let said = |of_old: &str, of_new: &str, args: &[&str]| {
        let mut c = bin();
        let out = two(&mut c, old.path(), new.path())
            .env("PHONEHOP_FAKE_SDK", of_old)
            .env("PHONEHOP_FAKE_SDK_2", of_new)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        text(&out).matches(way).count()
    };
    let both = ["--from", "FAKE01", "--to", "FAKE02"];
    let check = [&["check"][..], &both].concat();
    let transfer = [&["transfer", "--yes"][..], &both].concat();
    let one = ["check", "-d", "FAKE01"];
    for args in [&one[..], &check, &transfer] {
        assert_eq!(said("30", "34", args), 1, "{args:?}");
        assert_eq!(said("34", "34", args), 0, "{args:?}");
    }
    // The app helps nobody whose new phone is too old.
    for args in [&check, &transfer] {
        assert_eq!(said("34", "30", args), 0, "{args:?}");
        assert_eq!(said("30", "30", args), 0, "{args:?}");
    }
}
