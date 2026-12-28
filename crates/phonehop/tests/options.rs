//! Every option does what it says, and what is wrong with a command line is said.
#![cfg(feature = "fake")]

mod support;

use support::*;

#[test]
fn a_wrong_command_line_is_one_json_line_with_json() {
    for (args, says) in [
        (&["--json", "backup", "--level", "30"][..], "30"),
        (&["frobnicate", "--json"], "frobnicate"),
        (&["check", "--json", "--no-such-option"], "--no-such-option"),
        (&["--json"], "Usage"),
    ] {
        let out = bin().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(64), "{args:?}: {}", text(&out));
        let lines = events(&out);
        assert_eq!(lines.len(), 1, "{args:?}: {}", text(&out));
        assert_eq!(lines[0]["event"], "error", "{args:?}");
        let message = lines[0]["message"].as_str().unwrap();
        assert!(message.contains(says), "{args:?}: {message}");
        assert!(!message.starts_with("error"), "{args:?}: {message}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }
    // Help is text, also with --json, and after `--` it is a file name.
    let out = bin().args(["--json", "--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out).contains("Usage: phonehop"), "{}", text(&out));
    let args = ["inspect", "--", "a", "--json"];
    let out = bin().args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
}

/// The real way to a phone, with an adb that only knows how to list this one.
#[cfg(unix)]
#[test]
fn a_connected_phone_that_is_not_ready_is_not_called_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let adb = tmp.path().join("adb");
    let state = "no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-2";
    let script = format!("#!/bin/sh\necho 'List of devices attached'\necho 'A1B2C3 {state}'\n");
    phonehop_core::fake_phone::make_program(&adb, &script);
    for args in [&["check"][..], &["check", "-d", "A1B2C3"]] {
        let out = bin().arg("--adb").arg(&adb).args(args).output().unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(64), "{t}");
        assert!(t.contains("Phone A1B2C3 (no permissions)"), "{t}");
        assert!(t.contains("udev") && !t.contains("No phone found"), "{t}");
    }
}

/// `--apps "$LIST"` with `LIST` unset would make a backup without apps that looks complete.
#[test]
fn a_list_with_nothing_in_it_is_a_usage_error() {
    let phone = phone_dir();
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("old"), None, false);
    let new = tmp.path().join("new");
    for (cmd, path) in [
        (&["backup", "--no-encrypt", "--to"][..], &new),
        (&["restore"], &backup),
    ] {
        for option in ["--only", "--apps"] {
            for list in ["", ",", " , "] {
                let commands = tmp.path().join("commands");
                let out = fake(&mut bin(), phone.path())
                    .env("PHONEHOP_FAKE_DUMP_COMMANDS", &commands)
                    .args(cmd)
                    .arg(path)
                    .args([option, list])
                    .output()
                    .unwrap();
                let t = text(&out);
                assert_eq!(
                    out.status.code(),
                    Some(64),
                    "{cmd:?} {option} {list:?}: {t}"
                );
                assert!(t.contains(option) && t.contains("empty"), "{option}: {t}");
                assert!(!commands.exists(), "{cmd:?} {option} opened the phone");
            }
        }
    }
    assert!(!new.exists());
}

#[test]
fn a_restore_of_nothing_says_why() {
    let phone = tempfile::tempdir().unwrap();
    std::fs::create_dir(phone.path().join("Download")).unwrap();
    std::fs::write(phone.path().join("Download/doc.pdf"), b"pdf").unwrap();
    let dest = tempfile::tempdir().unwrap();
    let out = fake(&mut bin(), phone.path())
        .args(["backup", "--no-encrypt", "--to"])
        .arg(dest.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = fake(&mut bin(), phone.path())
        .args(["restore", "--only", "photos"])
        .arg(only_entry(dest.path()))
        .output()
        .unwrap();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(64), "{t}");
    assert_eq!(t, "error: Nothing to restore: what was chosen is empty.\n");
}

/// A backup through the program, with `args`; its exit code has to be `code`.
fn backup(cmd: &mut std::process::Command, args: &[&str], code: i32) -> tempfile::TempDir {
    let dest = tempfile::tempdir().unwrap();
    let out = cmd
        .arg("backup")
        .args(args)
        .arg("--to")
        .arg(dest.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{args:?}: {}", text(&out));
    dest
}

fn manifest(backup: &std::path::Path) -> serde_json::Value {
    let out = bin()
        .args(["inspect", "--json"])
        .arg(backup)
        .output()
        .unwrap();
    json(&out)["manifest"].clone()
}

#[test]
fn backup_uses_its_options() {
    let phone = phone_dir();
    let run = |args: &[&str]| {
        let args = [&["--no-encrypt"], args].concat();
        let dest = backup(fake(&mut bin(), phone.path()), &args, 0);
        let m = manifest(&only_entry(dest.path()));
        let series: Vec<String> = m["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| format!("{} {}", p["series"].as_str().unwrap(), p["entries"]))
            .collect();
        (series, m["options"]["compression_level"].as_i64().unwrap())
    };
    // A folder counts as an entry too.
    let all = ["media/DCIM 3".to_string(), "media/Download 2".into()];
    assert_eq!(run(&[]), (all.to_vec(), 3));
    assert_eq!(run(&["--level", "19"]), (all.to_vec(), 19));
    assert_eq!(run(&["--only", "photos"]).0, all[..1]);
    let (series, _) = run(&["--exclude", "*.pdf", "--exclude", "DCIM"]);
    assert_eq!(series, ["media/Download 1"]);
}

#[test]
fn restore_uses_only_and_apps() {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let dest = backup(
        fake(&mut bin(), phone.path()).env("PHONEHOP_FAKE_APPS", two_apps_file(extra.path())),
        &["--no-encrypt"],
        0,
    );
    let restore = |args: &[&str]| {
        let empty = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), empty.path())
            .args(["restore", "--json"])
            .args(args)
            .arg(only_entry(dest.path()))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        let items = outcomes(&out);
        let done = items.into_iter().filter(|(_, outcome)| outcome == "done");
        done.map(|(item, _)| item).collect::<Vec<_>>()
    };
    let (photos, gallery) = ("photos:DCIM", "media-scan");
    let chat = "apps:com.example.chat";
    assert_eq!(
        restore(&[]),
        [
            chat,
            "apps:com.example.mail",
            "files:Download",
            gallery,
            "permissions:com.example.chat",
            "permissions:com.example.mail",
            photos
        ]
    );
    assert_eq!(restore(&["--only", "photos"]), [gallery, photos]);
    assert_eq!(restore(&["--only", "apps", "--apps", CHAT]), [chat]);
}

/// Android's media scan once sat silent for 10 minutes: now a person reads what the phone is
/// doing, and a scan that does not answer in time is a note, not a failure.
#[test]
fn a_media_scan_that_never_answers_is_said_and_ends_well() {
    let phone = phone_dir();
    let dest = backup(fake(&mut bin(), phone.path()), &["--no-encrypt"], 0);
    let restore = |json: bool| {
        let empty = tempfile::tempdir().unwrap();
        let mut cmd = bin();
        fake(&mut cmd, empty.path()).env("PHONEHOP_FAKE_SCAN_HANGS", "1");
        cmd.arg("restore");
        if json {
            cmd.arg("--json");
        }
        let out = cmd.arg(only_entry(dest.path())).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        out
    };
    let t = text(&restore(false));
    let said = t.find("The phone is adding the restored files to its gallery.");
    let ended = t.find("done     media-scan");
    assert!(said.is_some() && said < ended, "{t}");
    assert!(
        t.contains("or a restart of the phone, to show the restored files"),
        "{t}"
    );
    let out = restore(true);
    assert_eq!(outcomes(&out)["media-scan"], "done", "{}", text(&out));
    let warned = events(&out).into_iter().any(|e| {
        e["report"]["item"] == "media-scan"
            && e["report"]["warnings"][0]
                .as_str()
                .unwrap_or("")
                .contains("restart of the phone")
    });
    assert!(warned, "{}", text(&out));
}

/// Scripts take exit code 2 for "some items failed".
#[test]
fn a_job_with_a_failed_item_exits_2() {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let dest = backup(
        fake(&mut bin(), phone.path())
            .env("PHONEHOP_FAKE_APPS", two_apps_file(extra.path()))
            .env("PHONEHOP_FAKE_BROKEN_APP", CHAT),
        &["--no-encrypt"],
        2,
    );
    let made = only_entry(dest.path());
    let part = std::fs::read_dir(made.join("media"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().contains("DCIM"))
        .unwrap();
    let mut bytes = std::fs::read(&part).unwrap();
    bytes[10] ^= 1;
    std::fs::write(&part, bytes).unwrap();
    let empty = tempfile::tempdir().unwrap();
    let out = fake(&mut bin(), empty.path())
        .args(["restore", "--json", "--only", "photos,files"])
        .arg(&made)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let items = outcomes(&out);
    assert_eq!(items["photos:DCIM"], "failed", "{items:?}");
    assert_eq!(items["files:Download"], "done", "{items:?}");
}

/// Play Protect's setting is changed after `--pause-play-protect` only, or a yes in a terminal.
#[test]
fn play_protect_is_paused_only_when_the_user_says_so() {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let dest = backup(
        fake(&mut bin(), phone.path()).env("PHONEHOP_FAKE_APPS", apps_file(extra.path())),
        &["--no-encrypt", "--only", "apps"],
        0,
    );
    let paused = |mut c: std::process::Command, args: &[&str]| {
        let commands = extra.path().join("commands");
        let empty = tempfile::tempdir().unwrap();
        let out = within_time(
            fake(&mut c, empty.path())
                .env("PHONEHOP_FAKE_DUMP_COMMANDS", &commands)
                .arg("restore")
                .args(args)
                .arg(only_entry(dest.path())),
        );
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        let sent = std::fs::read_to_string(&commands).unwrap();
        sent.contains("settings put global verifier_verify_adb_installs 0")
    };
    assert!(paused(bin(), &["--pause-play-protect"]));
    assert!(!paused(bin(), &[]));
    assert!(!paused(bin(), &["--yes"]));
    assert!(paused(answering(&["y", "y"]), &[]));
    assert!(paused(answering(&["y", ""]), &[]));
    assert!(!paused(answering(&["y", "n"]), &[]));
    assert!(!paused(answering(&["y"]), &[]), "the input ended");
    assert!(paused(answering(&["y"]), &["--pause-play-protect"]));
}

/// Both replace something on the phone that cannot be brought back.
#[test]
fn app_data_and_device_ids_need_a_yes() {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let mut c = bin();
    c.env("PHONEHOP_PASSWORD", "pw")
        .env("PHONEHOP_TEST_WORK_FACTOR", "1");
    let only = ["--only", "apps,appdata,deviceid"];
    let dest = backup(rooted(&mut c, phone.path(), extra.path()), &only, 0);
    let restore = |mut c: std::process::Command, args: &[&str]| {
        within_time(
            rooted(&mut c, phone.path(), extra.path())
                .env("PHONEHOP_PASSWORD", "pw")
                .arg("restore")
                .args(args)
                .arg(only_entry(dest.path())),
        )
    };
    // A script that does not say --yes keeps what the phone has. When it names them, it must
    // see that they did not come (as contacts, review-04 M10): failed, exit code 2.
    let both = ["--only", "appdata,deviceid"];
    for json in [true, false] {
        let mut args = both.to_vec();
        args.extend(json.then_some("--json"));
        let out = restore(bin(), &args);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {t}");
        if json {
            let items = outcomes(&out);
            assert_eq!(items["appdata:com.example.chat"], "failed", "{items:?}");
            assert_eq!(items["deviceid"], "failed", "{items:?}");
        } else {
            assert!(t.contains("FAILED   deviceid"), "{t}");
        }
        let because = t.matches("needs confirmation (--yes)").count();
        assert!(because >= 3, "{args:?}: {t}");
    }
    for only in ["appdata", "deviceid"] {
        let out = restore(bin(), &["--json", "--only", only]);
        assert_eq!(out.status.code(), Some(2), "{only}: {}", text(&out));
    }
    // Not named: app data is left out as before, and no failure. Device IDs come only when
    // they are asked for.
    let out = restore(bin(), &["--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let items = outcomes(&out);
    assert_eq!(items["appdata:com.example.chat"], "skipped", "{items:?}");
    assert!(!items.contains_key("deviceid"), "{items:?}");
    let items = outcomes(&restore(bin(), &["--json", "--yes", "--only", "appdata"]));
    assert_eq!(items["appdata:com.example.chat"], "done", "{items:?}");
    // Without the app there: giving an ID to one stops the phone's screen and takes a while.
    let out = rooted(&mut bin(), phone.path(), extra.path())
        .env_remove("PHONEHOP_FAKE_APPS")
        .env("PHONEHOP_PASSWORD", "pw")
        .args(["restore", "--json", "--yes", "--only", "deviceid"])
        .arg(only_entry(dest.path()))
        .output()
        .unwrap();
    assert_eq!(outcomes(&out)["deviceid"], "done", "{}", text(&out));

    // The question is about the picked apps only.
    let out = restore(answering(&["y"]), &["--only", "appdata", "--apps", CHAT]);
    let t = text(&out);
    assert!(t.contains("Replace the app data of 1 app(s)"), "{t}");

    // In a terminal: restore, app data, device IDs.
    let ends = |answers: &[&str]| {
        let out = restore(answering(answers), &both);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(0), "{answers:?}: {t}");
        assert!(t.contains("Replace the app data of 2 app(s)"), "{t}");
        assert!(t.contains("Restoring device IDs restarts"), "{t}");
        let word = |item: &str| {
            let line = |l: &&str| l.split_whitespace().nth(1) == Some(item);
            let line = t
                .lines()
                .find(line)
                .unwrap_or_else(|| panic!("{item}: {t}"));
            line.split_whitespace().next().unwrap().to_string()
        };
        (word("appdata:com.example.chat"), word("deviceid"))
    };
    let (done, skipped) = ("done".to_string(), "skipped".to_string());
    assert_eq!(ends(&["y", "yes", "n"]), (done, skipped.clone()));
    for no in [&["y", "n", "no"][..], &["y", "", ""], &["y"]] {
        assert_eq!(ends(no), (skipped.clone(), skipped.clone()), "{no:?}");
    }
}
