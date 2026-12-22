//! What phonehop asks, and what it makes of the answers.
#![cfg(feature = "fake")]

mod support;

use std::path::Path;
use std::process::{Command, Output};

use support::*;

const RESTORE: &str = "Restore ";
const PLAIN: &str = "WITHOUT a password?";

/// Restores photos and files to a phone that has none, in a terminal.
fn restore(backup: &Path, dump: &Path, answers: &[&str], args: &[&str]) -> Output {
    let empty = tempfile::tempdir().unwrap();
    within_time(
        fake(&mut answering(answers), empty.path())
            .env("PHONEHOP_FAKE_DUMP", dump)
            .arg("restore")
            .args(args)
            .arg(backup),
    )
}

fn asked(o: &Output, question: &str) -> usize {
    String::from_utf8_lossy(&o.stderr).matches(question).count()
}

/// How a restore ends after these answers, and whether it put anything on the phone.
fn restore_after(answers: &[&str]) -> (Option<i32>, bool, usize) {
    let dest = tempfile::tempdir().unwrap();
    let backup = make_backup(dest.path(), None, false);
    let dump = tempfile::tempdir().unwrap();
    let out = restore(&backup, dump.path(), answers, &[]);
    let restored = dump.path().join("DCIM/Camera/a.jpg").exists();
    (out.status.code(), restored, asked(&out, RESTORE))
}

#[test]
fn a_restore_starts_after_yes_or_an_empty_line_only() {
    for yes in ["", "y", "Y", "yes", " YES "] {
        assert_eq!(restore_after(&[yes]), (Some(0), true, 1), "{yes:?}");
    }
    for no in ["n", "N", "no", "No "] {
        assert_eq!(restore_after(&[no]), (Some(1), false, 1), "{no:?}");
    }
}

#[test]
fn an_unclear_answer_is_asked_again() {
    for unclear in ["cancel", "nope", "yess", "0", "\u{1b}[A"] {
        assert_eq!(
            restore_after(&[unclear, "n"]),
            (Some(1), false, 2),
            "{unclear:?}"
        );
    }
    assert_eq!(restore_after(&["what?", "hm", "y"]), (Some(0), true, 3));
}

#[test]
fn the_end_of_input_starts_no_restore() {
    assert_eq!(restore_after(&[]), (Some(1), false, 1));
    assert_eq!(restore_after(&["cancel"]), (Some(1), false, 2));
}

#[test]
fn overwriting_needs_a_yes_and_says_what_it_does() {
    let dest = tempfile::tempdir().unwrap();
    let backup = make_backup(dest.path(), None, false);
    let phone = phone_dir();
    std::fs::write(phone.path().join("DCIM/Camera/a.jpg"), b"mine").unwrap();
    let restore = |answers: &[&str], args: &[&str]| {
        let dump = tempfile::tempdir().unwrap();
        let out = within_time(
            fake(&mut answering(answers), phone.path())
                .env("PHONEHOP_FAKE_DUMP", dump.path())
                .arg("restore")
                .args(args)
                .arg(&backup),
        );
        let warned = asked(&out, "Files the phone already has will be REPLACED.") > 0;
        let after = std::fs::read(dump.path().join("DCIM/Camera/a.jpg"));
        (out.status.code(), warned, after.ok().map(|a| a == b"mine"))
    };
    for no in [&[""][..], &["n"], &[]] {
        assert_eq!(
            restore(no, &["--overwrite"]),
            (Some(1), true, None),
            "{no:?}"
        );
    }
    let (code, warned, kept) = restore(&["y"], &["--overwrite"]);
    assert_eq!((code, warned, kept), (Some(0), true, Some(false)));
    let (code, warned, _) = restore(&[""], &[]);
    assert_eq!((code, warned), (Some(0), false));
}

/// `backup` in a terminal: the exit code, and the backup if there is one.
fn backup(cmd: &mut Command) -> (Output, Option<bool>) {
    let phone = phone_dir();
    let dest = tempfile::tempdir().unwrap();
    let out = within_time(
        fake(cmd, phone.path())
            .env("PHONEHOP_TEST_WORK_FACTOR", "1")
            .args(["backup", "--to"])
            .arg(dest.path()),
    );
    let made = std::fs::read_dir(dest.path()).unwrap().next().is_some();
    let encrypted = made.then(|| {
        let header = std::fs::read(only_entry(dest.path()).join("header.json")).unwrap();
        let header: serde_json::Value = serde_json::from_slice(&header).unwrap();
        header["encrypted"].as_bool().unwrap()
    });
    (out, encrypted)
}

#[test]
fn no_password_needs_a_yes() {
    for yes in ["y", "yes", "YES"] {
        let (out, encrypted) = backup(&mut answering(&["", yes]));
        assert_eq!(encrypted, Some(false), "{yes:?}: {}", text(&out));
        assert_eq!(out.status.code(), Some(0), "{yes:?}: {}", text(&out));
    }
    // Everything else leads back to the password.
    for no in ["", "n", "no"] {
        let (out, encrypted) = backup(&mut answering(&["", no, "pw", "pw"]));
        assert_eq!(encrypted, Some(true), "{no:?}: {}", text(&out));
    }
    let (out, encrypted) = backup(&mut answering(&["", "sure", "no", "pw", "pw"]));
    assert_eq!(encrypted, Some(true), "{}", text(&out));
    assert_eq!(asked(&out, PLAIN), 2, "{}", text(&out));
}

#[test]
fn passwords_that_differ_are_asked_again() {
    let (out, encrypted) = backup(&mut answering(&["one", "two", "pw", "pw"]));
    assert_eq!(encrypted, Some(true), "{}", text(&out));
    assert!(text(&out).contains("don't match"), "{}", text(&out));
}

#[test]
fn the_end_of_input_makes_no_backup() {
    for answers in [&[][..], &[""], &["pw"]] {
        let (out, encrypted) = backup(&mut answering(answers));
        assert_eq!(encrypted, None, "{answers:?}: {}", text(&out));
        assert_eq!(out.status.code(), Some(64), "{answers:?}: {}", text(&out));
        assert!(
            text(&out).contains("No password given"),
            "{answers:?}: {}",
            text(&out)
        );
    }
}

/// `devices` on a computer without adb. The download would go through a proxy that is not
/// there, so it can only fail.
fn without_adb(cmd: &mut Command) -> Output {
    let nothing = tempfile::tempdir().unwrap();
    within_time(
        cmd.env_remove("PHONEHOP_ADB")
            .env("PATH", nothing.path())
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9"),
    )
}

const DOWNLOAD: &str = "Download Google's platform-tools";

#[test]
fn adb_is_downloaded_after_yes_or_an_empty_line_only() {
    if phonehop_core::device::adb_program::pinned_for_host().is_none() {
        return; // nothing to offer on this computer
    }
    for (answers, times, downloads) in [
        (&["n"][..], 1, false),
        (&["no"], 1, false),
        (&["cancel", "No"], 2, false),
        (&[], 1, false),
        (&["y"], 1, true),
        (&["yes"], 1, true),
        (&[""], 1, true),
    ] {
        let out = without_adb(answering(answers).arg("devices"));
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{answers:?}: {t}");
        assert_eq!(asked(&out, DOWNLOAD), times, "{answers:?}: {t}");
        assert_eq!(t.contains("download failed"), downloads, "{answers:?}: {t}");
        assert_ne!(
            t.contains("adb was not found; "),
            downloads,
            "{answers:?}: {t}"
        );
    }
}

/// The one line that `--json` prints when a command cannot start.
fn error_event(o: &Output) -> String {
    let lines = events(o);
    assert_eq!(lines.len(), 1, "{}", text(o));
    assert_eq!(lines[0]["event"], "error", "{}", text(o));
    lines[0]["message"].as_str().unwrap().to_string()
}

#[test]
fn json_never_asks() {
    let phone = phone_dir();
    let dest = tempfile::tempdir().unwrap();
    let secret = make_backup(&dest.path().join("secret"), Some("pw"), false);
    let new = dest.path().join("new");

    let out = without_adb(answering(&["y"]).args(["devices", "--json"]));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(error_event(&out).contains("--download-adb"));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    let answers = ["pw", "pw", "y", "y", "y"];
    for args in [&["backup", "--to"][..], &["restore"], &["inspect"]] {
        let path = if args[0] == "backup" { &new } else { &secret };
        let out = within_time(
            fake(&mut answering(&answers), phone.path())
                .arg("--json")
                .args(args)
                .arg(path),
        );
        assert_eq!(out.status.code(), Some(64), "{args:?}: {}", text(&out));
        assert!(error_event(&out).contains("--password-file"), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }
    assert!(!new.exists());
}
