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
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let adb = tmp.path().join("adb");
    let state = "no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-2";
    let script = format!("#!/bin/sh\necho 'List of devices attached'\necho 'A1B2C3 {state}'\n");
    std::fs::write(&adb, script).unwrap();
    std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).unwrap();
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
                assert!(!commands.exists(), "{cmd:?} {option} used the phone");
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
