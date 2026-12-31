//! What phonehop prints: nothing in it can harm a terminal, and nobody has to read it to the end.
#![cfg(feature = "fake")]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use support::*;

/// Runs a command whose output nobody reads: `closed` gives up at once, like `| true`.
fn unread(cmd: &mut Command, stdout: bool, stderr: bool) -> Output {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if stdout {
        drop(child.stdout.take());
    }
    if stderr {
        drop(child.stderr.take());
    }
    child.wait_with_output().unwrap()
}

/// A backup of one app with `--json`, and the state folder's journal afterwards.
fn app_backup(dest: &Path) -> PathBuf {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let out = fake(&mut bin(), phone.path())
        .env("PHONEHOP_FAKE_APPS", apps_file(extra.path()))
        .args(["backup", "--no-encrypt", "--to"])
        .arg(dest)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    only_entry(dest)
}

#[test]
fn a_backup_goes_on_when_nobody_reads_its_events() {
    let phone = phone_dir();
    for args in [&["--json"][..], &[]] {
        let dest = tempfile::tempdir().unwrap();
        let out = unread(
            fake(&mut bin(), phone.path())
                .args(args)
                .args(["backup", "--no-encrypt", "--to"])
                .arg(dest.path()),
            true,
            true,
        );
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let backup = only_entry(dest.path());
        assert!(backup.join("manifest.json").is_file(), "{args:?}");
        assert!(backup.join("report.json").is_file(), "{args:?}");
        let out = bin().arg("verify").arg(&backup).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    }
}

#[test]
fn a_restore_nobody_watches_switches_play_protect_back_on() {
    let dest = tempfile::tempdir().unwrap();
    let backup = app_backup(dest.path());
    let extra = tempfile::tempdir().unwrap();
    let commands = extra.path().join("commands");
    let apps = extra.path().join("apps");
    let empty = tempfile::tempdir().unwrap();
    let out = unread(
        fake(&mut bin(), empty.path())
            .env("PHONEHOP_FAKE_DUMP_COMMANDS", &commands)
            .env("PHONEHOP_FAKE_DUMP_APPS", &apps)
            .args(["restore", "--json", "--pause-play-protect", "--yes"])
            .arg(&backup),
        true,
        false,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(text(&out), "");
    let installed = std::fs::read_to_string(&apps).unwrap();
    assert!(installed.contains("com.example.chat"), "{installed}");
    let commands = std::fs::read_to_string(&commands).unwrap();
    let settings: Vec<&str> = commands
        .lines()
        .filter(|c| c.contains("verifier_verify_adb_installs"))
        .collect();
    assert!(settings.iter().any(|c| c.contains("put")), "{settings:?}");
    let last = settings.last().unwrap();
    assert!(last.contains("delete"), "back as it was: {settings:?}");
    let journal = std::fs::read_to_string(state_dir().join("journal.json")).unwrap_or_default();
    assert!(!journal.contains("verifier"), "{journal}");
}

#[test]
fn commands_that_only_print_end_quietly_when_nobody_reads() {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let backup = app_backup(dest.path());
    let stopped = make_backup(&extra.path().join("stopped"), None, true);
    let wrong = extra.path().join("no-backup");
    let path = |p: &Path| p.to_str().unwrap().to_string();
    for (args, code) in [
        (vec!["devices".into()], 0),
        (vec!["check".into(), "--apps".into()], 0),
        (vec!["inspect".into(), path(&backup)], 0),
        (vec!["verify".into(), path(&backup)], 0),
        (vec!["verify".into(), path(&stopped)], 2),
        (vec!["inspect".into(), path(&wrong)], 64),
        (vec!["--help".into()], 0),
        (vec!["frobnicate".into()], 64),
    ] {
        for json in [false, true] {
            let mut c = bin();
            fake(&mut c, phone.path())
                .env("PHONEHOP_FAKE_APPS", apps_file(extra.path()))
                .args(&args);
            if json {
                c.arg("--json");
            }
            let out = unread(&mut c, true, false);
            assert_eq!(out.status.code(), Some(code), "{args:?}: {}", text(&out));
            assert!(!text(&out).contains("panicked"), "{args:?}: {}", text(&out));
            let out = unread(&mut c, true, true);
            assert_eq!(out.status.code(), Some(code), "{args:?}, both closed");
        }
    }
}

/// A full disk is not a reader who left: the user has to know that the text is not complete.
#[cfg(target_os = "linux")]
#[test]
fn output_that_cannot_be_written_is_an_error_but_stops_no_job() {
    let full = || {
        Stdio::from(
            std::fs::File::options()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
    };
    let phone = phone_dir();
    let out = fake(&mut bin(), phone.path())
        .arg("check")
        .stdout(full())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("error: "), "{}", text(&out));
    let dest = tempfile::tempdir().unwrap();
    let out = fake(&mut bin(), phone.path())
        .args(["backup", "--json", "--no-encrypt", "--to"])
        .arg(dest.path())
        .stdout(full())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let warnings = text(&out).matches("warning: ").count();
    assert_eq!(warnings, 1, "{}", text(&out));
    assert!(only_entry(dest.path()).join("report.json").is_file());
}

/// Bytes that a terminal acts on; `\n` ends a line and `\r` goes back to its start.
fn control_bytes(o: &[u8]) -> Vec<char> {
    let shown = String::from_utf8_lossy(o);
    shown
        .chars()
        .filter(|c| c.is_control() && *c != '\n')
        .collect()
}

#[test]
fn names_from_a_phone_or_a_backup_cannot_drive_the_terminal() {
    let phone = phone_dir();
    let extra = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let apps = apps_file(extra.path());
    let odd = r"1.7\u001b]0;owned\u0007\u009b2J\u007f\u202e";
    let json = std::fs::read_to_string(&apps).unwrap().replace("1.7", odd);
    std::fs::write(&apps, json).unwrap();
    let run = |cmd: &mut Command| {
        let out = fake(cmd, phone.path())
            .env("PHONEHOP_FAKE_APPS", &apps)
            .output()
            .unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert_eq!(control_bytes(&out.stdout), [], "{t:?}");
        assert_eq!(control_bytes(&out.stderr), [], "{t:?}");
        t
    };
    // Per item, a backup names the version.
    let t = run(bin()
        .args(["backup", "--no-encrypt", "--to"])
        .arg(dest.path()));
    assert!(t.contains("1.7<U+001B>]0;owned"), "{t}");
    let backup = only_entry(dest.path());
    let t = run(bin().arg("inspect").arg(&backup));
    assert!(
        t.contains("1.7<U+001B>]0;owned<U+0007><U+009B>2J<U+007F><U+202E>"),
        "{t}"
    );
    // JSON says the same as JSON does it.
    let t = run(bin().args(["inspect", "--json"]).arg(&backup));
    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
    assert_eq!(
        v["manifest"]["apps"][0]["version_name"],
        "1.7\u{1b}]0;owned\u{7}\u{9b}2J\u{7f}\u{202e}"
    );
    run(bin().arg("verify").arg(&backup));
    run(bin().arg("restore").arg(&backup));
}

/// Windows allows no such folder.
#[cfg(unix)]
#[test]
fn a_question_cannot_drive_the_terminal() {
    let phone = phone_dir();
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("odd\u{1b}[2J"), None, false);
    let out = within_time(
        fake(&mut answering(&["n"]), phone.path())
            .arg("restore")
            .arg(&backup),
    );
    let t = text(&out);
    assert_eq!(out.status.code(), Some(1), "{t}");
    assert!(t.contains("odd<U+001B>[2J"), "{t}");
    assert_eq!(control_bytes(&out.stderr), [], "{t:?}");
}

#[test]
fn a_stopped_backup_is_not_called_saved() {
    let phone = phone_dir();
    let dest = tempfile::tempdir().unwrap();
    let run = |stop: bool| {
        let mut c = bin();
        if stop {
            c.env("PHONEHOP_FAKE_STAYS_GONE", "1");
        }
        fake(&mut c, phone.path())
            .args(["backup", "--no-encrypt", "--to"])
            .arg(dest.path())
            .output()
            .unwrap()
    };
    let done = run(false);
    assert_eq!(done.status.code(), Some(0), "{}", text(&done));
    assert!(text(&done).contains("Backup saved in: "), "{}", text(&done));
    std::fs::remove_dir_all(only_entry(dest.path())).unwrap();
    let stopped = run(true);
    let t = text(&stopped);
    assert_eq!(stopped.status.code(), Some(1), "{t}");
    assert!(t.contains("Unfinished backup in: "), "{t}");
    assert!(!t.contains("Backup saved in"), "{t}");
}

/// "Backup is OK" must not be read as "everything is in it".
#[test]
fn a_backup_and_verify_say_what_is_not_copied() {
    const NOT_COPIED: &str = "This version of phonehop does not copy RCS chats (the messaging app keeps them \
        for itself), message drafts and messages that were not sent, voicemail, blocked numbers, an SD card, a work profile, Samsung's Secure Folder, or apps that came with the phone \
        (only their app media).";
    let phone = phone_dir();
    let dest = tempfile::tempdir().unwrap();
    let run = |cmd: &mut Command| {
        let out = fake(cmd, phone.path()).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    let t = run(bin()
        .args(["backup", "--no-encrypt", "--to"])
        .arg(dest.path()));
    let (_, summary) = t.split_once("Summary:").unwrap();
    assert_eq!(summary.matches(NOT_COPIED).count(), 1, "{t}");
    let backup = only_entry(dest.path());
    let t = run(bin().arg("verify").arg(&backup));
    let (_, verdict) = t.split_once("Backup is OK.").unwrap();
    assert_eq!(verdict.matches(NOT_COPIED).count(), 1, "{t}");
    // A restore copies nothing from a phone.
    let t = run(bin().arg("restore").arg(&backup));
    assert!(!t.contains("does not copy"), "{t}");
    // Where the verdict is not OK, it says something else first.
    let stopped = make_backup(&dest.path().join("stopped"), None, true);
    let out = bin().arg("verify").arg(&stopped).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(!text(&out).contains("does not copy"), "{}", text(&out));
}

/// What an old Android keeps from phonehop is said once, and after it how it can come all the same.
#[test]
fn a_backup_says_once_what_an_old_android_keeps() {
    const LOCK: &str = "Needs Android 12 or newer on this phone";
    const WAY: &str = "The app SMS Backup & Restore can save";
    let phone = phone_dir();
    let run = |sdk: &str, args: &[&str], code: i32| {
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), phone.path())
            .env("PHONEHOP_FAKE_SDK", sdk)
            .args(["backup", "--no-encrypt", "--to"])
            .arg(dest.path())
            .args(args)
            .output()
            .unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {t}");
        t
    };
    let said = |t: &str| (t.matches(LOCK).count(), t.matches(WAY).count());
    // Asked for by name it fails, and alone there is nothing to back up.
    for (args, code) in [
        (&[][..], 0),
        (&["--only", "calls,photos"], 2),
        (&["--only", "calls"], 64),
    ] {
        let t = run("30", args, code);
        assert_eq!(said(&t), (1, 1), "{args:?}: {t}");
        assert!(t.find(LOCK) < t.find(WAY), "{t}");
        let saved = t.find("Backup saved in");
        assert_eq!(saved.is_some(), code != 64, "{t}");
        assert!(
            t.find("Summary:") < t.find(LOCK) && saved < t.find(WAY),
            "{t}"
        );
    }
    for (sdk, args) in [("34", &[][..]), ("30", &["--only", "photos"])] {
        assert_eq!(said(&run(sdk, args, 0)), (0, 0), "{sdk} {args:?}");
    }
    // A script needs no advice.
    for (args, code) in [(&["--json"][..], 0), (&["--json", "--only", "calls"], 64)] {
        assert_eq!(said(&run("30", args, code)).1, 0, "{args:?}");
    }
}

/// Before it copies photos and files, phonehop knows only the space they use on the phone. What
/// it says when they are done counts their bytes.
#[test]
fn sizes_before_the_copy_are_called_about() {
    let phone = phone_dir();
    let dest = tempfile::tempdir().unwrap();
    let out = fake(&mut bin(), phone.path())
        .args(["backup", "--no-encrypt", "--to"])
        .arg(dest.path())
        .output()
        .unwrap();
    let t = text(&out);
    assert!(out.status.success(), "{t}");
    let line = |start: &str| t.lines().find(|l| l.starts_with(start)).unwrap();
    assert!(
        line("Starting backup of ").ends_with(" (about 6.0 KB)"),
        "{t}"
    );
    assert_eq!(
        line("  photos:DCIM "),
        "  photos:DCIM (about 5.0 KB)",
        "{t}"
    );
    assert!(!line("  done     photos:DCIM ").contains("about"), "{t}");
}

/// A computer that goes to sleep stops every kind of job. With the fake phone nothing is
/// started that keeps it awake, so each job says what the user has to do, once: also a move
/// that keeps a copy, which is two jobs. With --json it says nothing.
#[test]
fn every_job_says_that_the_computer_has_to_stay_on() {
    let old = phone_dir();
    let made = tempfile::tempdir().unwrap();
    let backup = make_backup(made.path(), None, false);
    let said = |json: bool, args: &[&std::ffi::OsStr]| {
        let new = tempfile::tempdir().unwrap();
        let restores = args[0] == "restore";
        let mut cmd = bin();
        fake(&mut cmd, if restores { new.path() } else { old.path() })
            .env("PHONEHOP_FAKE_DEVICE_2", new.path())
            .args(json.then_some("--json"))
            .args(args);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
        let line = "Keep this computer plugged in and on until phonehop is done";
        text(&out).matches(line).count()
    };
    for (json, times) in [(false, 1), (true, 0)] {
        let dest = tempfile::tempdir().unwrap();
        let jobs: [&[&std::ffi::OsStr]; 4] = [
            &[
                "backup".as_ref(),
                "--no-encrypt".as_ref(),
                "--to".as_ref(),
                dest.path().as_ref(),
            ],
            &["restore".as_ref(), "--yes".as_ref(), backup.as_ref()],
            &[
                "transfer".as_ref(),
                "--yes".as_ref(),
                "--from=FAKE01".as_ref(),
                "--to=FAKE02".as_ref(),
            ],
            &[
                "transfer".as_ref(),
                "--yes".as_ref(),
                "--from=FAKE01".as_ref(),
                "--to=FAKE02".as_ref(),
                "--no-encrypt".as_ref(),
                "--keep-copy".as_ref(),
                dest.path().as_ref(),
            ],
        ];
        for args in jobs {
            assert_eq!(said(json, args), times, "{args:?}, json: {json}");
        }
    }
}
