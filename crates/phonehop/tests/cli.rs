mod support;

use support::bin;

#[test]
fn version_flag_prints_name_and_version() {
    let out = bin().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        concat!("phonehop ", env!("CARGO_PKG_VERSION"))
    );
}

/// `--exclude` says how to name a `*`, a `?` or a backslash itself.
#[test]
fn the_help_of_exclude_names_its_escapes() {
    for command in ["backup", "transfer"] {
        let out = bin().args([command, "--help"]).output().unwrap();
        assert!(out.status.success());
        let help = String::from_utf8_lossy(&out.stdout);
        let line = help
            .lines()
            .find(|l| l.contains("--exclude"))
            .unwrap_or_default();
        assert!(
            help.contains(r"\*, \? and \\ stand for the character itself"),
            "{command}: {line}"
        );
    }
}

#[test]
fn usage_errors_exit_64() {
    let out = bin().arg("frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(64));
}

/// Without a terminal, `phonehop` alone shows the help and is a usage error, as before the
/// terminal UI. (With --json it is one error event: tests/options.rs.)
#[test]
fn no_command_without_a_terminal_prints_the_help() {
    let phone = tempfile::tempdir().unwrap();
    let out = bin()
        .env("PHONEHOP_FAKE_DEVICE", phone.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Usage") && err.contains("transfer"), "{err}");
    assert!(out.stdout.is_empty());
}

#[test]
fn a_path_that_is_not_a_backup_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let wrong = dir.path().join("not-a-backup");
    for cmd in ["verify", "inspect", "restore", "export"] {
        let mut c = bin();
        c.arg(cmd).arg(&wrong);
        if cmd == "export" {
            c.arg("--to").arg(dir.path());
        }
        let out = c.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(64), "{cmd}: {err}");
        assert!(err.contains("not-a-backup"), "{cmd}: {err}");
    }
}

#[cfg(feature = "fake")]
mod with_fake_phone {
    use super::support::*;
    use std::path::Path;
    use std::process::Output;

    #[test]
    fn devices_lists_the_phone() {
        let p = phone_dir();
        let out = fake(&mut bin(), p.path()).arg("devices").output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("FAKE01"));
    }

    #[test]
    fn check_shows_ready_and_locked_categories() {
        let p = phone_dir();
        let out = fake(&mut bin(), p.path()).arg("check").output().unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert!(t.contains("Photos & videos") && t.contains("ready"), "{t}");
        assert!(t.contains("App data") && t.contains("locked"), "{t}");

        let out = fake(&mut bin(), p.path())
            .args(["check", "--json"])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let photos = v["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["category"] == "photos")
            .unwrap();
        assert_eq!(photos["availability"]["state"], "available");
        assert!(photos["bytes"].as_u64().unwrap() >= 5000);
    }

    #[test]
    fn check_says_that_a_locked_phone_shows_no_sizes() {
        let p = phone_dir();
        let check = |args: &[&str]| {
            fake(&mut bin(), p.path())
                .env("PHONEHOP_FAKE_LOCKED", "1")
                .args(args)
                .output()
                .unwrap()
        };
        let out = check(&["check"]);
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert_eq!(t.matches("the phone is locked").count(), 1, "{t}");
        let photos = t.lines().find(|l| l.contains("Photos & videos")).unwrap();
        assert!(photos.trim_end().ends_with("ready"), "no size: {photos}");
        let v: serde_json::Value =
            serde_json::from_slice(&check(&["check", "--json"]).stdout).unwrap();
        let photos = v["categories"].as_array().unwrap().iter();
        let photos = photos.clone().find(|c| c["category"] == "photos").unwrap();
        assert!(photos["bytes"].is_null(), "{photos}");
        assert!(
            v["notices"][0].as_str().unwrap().contains("unlock it"),
            "{v}"
        );
    }

    #[test]
    fn check_works_while_another_phonehop_holds_the_phone_and_backup_does_not() {
        let p = phone_dir();
        let journal = phonehop_core::journal::Journal::new(state_dir());
        let _held = journal.lock_phone("FAKE01").unwrap().unwrap();
        let out = fake(&mut bin(), p.path()).arg("check").output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        assert!(
            text(&out).contains("note: another phonehop is working on this phone"),
            "{}",
            text(&out)
        );
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), p.path())
            .args(["backup", "--no-encrypt", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        assert!(
            text(&out).contains("another phonehop is working on this phone"),
            "{}",
            text(&out)
        );
    }

    #[test]
    fn check_shows_the_root_hint_for_root_only_rows() {
        let p = phone_dir();
        let out = fake(&mut bin(), p.path()).arg("check").output().unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert!(
            t.contains("not rooted") && t.contains("Needs a rooted phone"),
            "{t}"
        );
        assert!(t.contains("become available on a rooted phone"), "{t}");
    }

    #[test]
    fn a_damaged_journal_is_a_note_for_check_and_stops_a_backup() {
        let p = phone_dir();
        let state = tempfile::tempdir().unwrap();
        let journal = state.path().join("journal.json");
        std::fs::write(&journal, "[{").unwrap();
        let message = format!(
            "phonehop's cleanup journal {} is damaged",
            journal.display()
        );
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_STATE_DIR", state.path())
            .arg("check")
            .output()
            .unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert!(t.contains(&format!("note: {message}")), "{t}");
        assert!(t.contains("Photos & videos"), "{t}");

        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_STATE_DIR", state.path())
            .args(["backup", "--no-encrypt", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{t}");
        assert!(t.contains(&format!("error: {message}")), "{t}");
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
        assert_eq!(std::fs::read_to_string(&journal).unwrap(), "[{");
    }

    #[test]
    fn inspect_and_verify_a_backup() {
        let p = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let dev = phonehop_core::fake_phone::FakeDevice::from_dir(p.path(), 34).unwrap();
        let mut job = phonehop_core::engine::BackupJob::new(&dev, dest.path().to_path_buf());
        job.free_space = |_| Ok(u64::MAX);
        job.journal = phonehop_core::journal::Journal::new(dest.path().join(".state"));
        let (backup, _) =
            phonehop_core::engine::run_backup(job, &mut |_: &phonehop_core::engine::Event| {})
                .unwrap();

        let out = bin().arg("inspect").arg(&backup).output().unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert!(t.contains("Pixel 7") && t.contains("DCIM"), "{t}");

        let out = bin().arg("verify").arg(&backup).output().unwrap();
        assert!(out.status.success(), "{}", text(&out));

        let part = std::fs::read_dir(backup.join("media"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut b = std::fs::read(&part).unwrap();
        b[0] ^= 1;
        std::fs::write(&part, b).unwrap();
        let out = bin().arg("verify").arg(&backup).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        assert!(text(&out).contains("damaged"));
    }

    fn verify(backup: &Path, args: &[&str], password: Option<&str>) -> Output {
        let mut c = bin();
        if let Some(pw) = password {
            c.env("PHONEHOP_PASSWORD", pw);
        }
        c.arg("verify").arg(backup).args(args).output().unwrap()
    }

    #[test]
    fn verify_of_a_finished_backup_is_ok() {
        let dest = tempfile::tempdir().unwrap();
        for pw in [None, Some("pw")] {
            let backup = make_backup(&dest.path().join(pw.unwrap_or("plain")), pw, false);
            let out = verify(&backup, &[], pw);
            assert_eq!(out.status.code(), Some(0), "{}", text(&out));
            assert!(text(&out).contains("Backup is OK."), "{}", text(&out));
            let v = json(&verify(&backup, &["--json"], pw));
            assert_eq!(v["complete"], true, "{v}");
            assert_eq!(v["not_done"], serde_json::json!([]), "{v}");
        }
    }

    #[test]
    fn verify_says_what_a_stopped_backup_lacks() {
        let dest = tempfile::tempdir().unwrap();
        for pw in [None, Some("pw")] {
            let backup = make_backup(&dest.path().join(pw.unwrap_or("plain")), pw, true);
            let out = verify(&backup, &[], pw);
            let t = text(&out);
            assert_eq!(out.status.code(), Some(2), "{t}");
            assert!(!t.contains("Backup is OK."), "{t}");
            assert!(
                t.contains(
                    "The parts are intact, but this backup stopped before it finished. \
                     Not backed up: Photos & videos, Files & downloads."
                ),
                "{t}"
            );
            assert!(t.contains("Stopped early:"), "{t}");
            let v = json(&verify(&backup, &["--json"], pw));
            assert_eq!(v["complete"], false, "{v}");
            assert!(v["stopped"].is_string(), "{v}");
            assert_eq!(v["not_done"][0]["item"], "photos:DCIM", "{v}");
            assert_eq!(v["not_done"][0]["outcome"], "failed", "{v}");
            assert_eq!(v["not_done"][1]["item"], "files:Download", "{v}");
            assert_eq!(v["not_done"][1]["outcome"], "skipped", "{v}");
        }
    }

    #[test]
    fn verify_names_a_failed_item() {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), None, false);
        let path = backup.join("report.json");
        let before = std::fs::read(&path).unwrap();
        let mut r: serde_json::Value = serde_json::from_slice(&before).unwrap();
        let photos = r["items"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|i| i["item"] == "photos:DCIM")
            .unwrap();
        *photos = serde_json::json!({
            "item": "photos:DCIM", "category": "photos", "outcome": "failed", "error": "tar broke"
        });
        let after = serde_json::to_vec(&r).unwrap();
        std::fs::write(&path, &after).unwrap();
        let sha256 = phonehop_core::checksum::sha256;
        let list = backup.join("checksums.sha256");
        let sums = std::fs::read_to_string(&list).unwrap();
        std::fs::write(&list, sums.replace(&sha256(&before), &sha256(&after))).unwrap();
        let out = verify(&backup, &[], None);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(2), "{t}");
        assert!(
            t.contains(
                "The parts are intact, but this backup finished with failed items. \
                 Not backed up: Photos & videos."
            ),
            "{t}"
        );
        assert!(t.contains("photos:DCIM") && t.contains("tar broke"), "{t}");
    }

    #[test]
    fn verify_of_a_backup_without_a_report_is_not_ok() {
        let dest = tempfile::tempdir().unwrap();
        for (pw, given, file) in [
            (None, None, "report.json"),
            (Some("pw"), Some("pw"), "report.json.age"),
            // Whether the report is there shows without the password.
            (Some("pw"), None, "report.json.age"),
        ] {
            let parent = tempfile::tempdir_in(dest.path()).unwrap();
            let backup = make_backup(parent.path(), pw, false);
            std::fs::remove_file(backup.join(file)).unwrap();
            let out = verify(&backup, &[], given);
            let t = text(&out);
            assert_eq!(out.status.code(), Some(2), "{t}");
            assert!(
                t.contains("The parts are intact, but this backup was interrupted"),
                "{t}"
            );
            assert!(!t.contains("Backup is OK."), "{t}");
            let v = json(&verify(&backup, &["--json"], given));
            assert_eq!(v["complete"], false, "{v}");
            assert_eq!(v["has_report"], false, "{v}");
        }
    }

    /// The phone's tar could not read some files: the item is done, with a warning.
    #[test]
    fn verify_shows_the_warnings_of_the_backup() {
        use phonehop_core::engine::{BackupJob, Event, run_backup};
        let dest = tempfile::tempdir().unwrap();
        let p = phone_dir();
        let dev = phonehop_core::fake_phone::FakeDevice::from_dir(p.path(), 34).unwrap();
        dev.set_tar_exit(1);
        let mut job = BackupJob::new(&dev, dest.path().to_path_buf());
        job.free_space = |_| Ok(u64::MAX);
        job.journal = phonehop_core::journal::Journal::new(dest.path().join(".state"));
        let (backup, _) = run_backup(job, &mut |_: &Event| {}).unwrap();
        let out = verify(&backup, &[], None);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(0), "{t}");
        assert!(t.contains("warning: photos:DCIM: "), "{t}");
        assert!(t.contains("could not be read"), "{t}");
        assert!(!t.contains("Backup is OK."), "{t}");
        assert!(
            t.contains("Backup is OK, but it was made with 2 warnings"),
            "{t}"
        );
        let v = json(&verify(&backup, &["--json"], None));
        assert_eq!(v["complete"], true, "{v}");
        assert_eq!(v["with_warnings"][0]["item"], "photos:DCIM", "{v}");
    }

    /// phonehop was killed while it copied: no manifest, no checksums, no report.
    #[test]
    fn verify_of_a_backup_killed_part_way_says_it_cannot_be_restored() {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), None, false);
        for f in ["report.json", "checksums.sha256", "manifest.json"] {
            std::fs::remove_file(backup.join(f)).unwrap();
        }
        let out = verify(&backup, &[], None);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{t}");
        assert!(t.contains("missing: manifest.json"), "{t}");
        assert!(
            t.contains("This backup was interrupted before it finished and cannot be restored"),
            "{t}"
        );
        let v = json(&verify(&backup, &["--json"], None));
        assert_eq!(v["complete"], false, "{v}");
    }

    /// `restore` and `inspect` name the folder and say what happened to it, as `verify` does.
    #[test]
    fn a_backup_killed_part_way_is_named_by_every_command() {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), None, false);
        for f in ["report.json", "checksums.sha256", "manifest.json"] {
            std::fs::remove_file(backup.join(f)).unwrap();
        }
        let p = phone_dir();
        for cmd in ["inspect", "restore", "export"] {
            let mut c = bin();
            fake(&mut c, p.path()).arg(cmd).arg(&backup);
            if cmd == "export" {
                c.arg("--to").arg(dest.path());
            }
            let out = c.output().unwrap();
            let t = text(&out);
            assert_eq!(out.status.code(), Some(1), "{cmd}: {t}");
            assert!(t.contains(&backup.display().to_string()), "{cmd}: {t}");
            assert!(t.contains("interrupted before it finished"), "{cmd}: {t}");
        }
    }

    #[test]
    fn a_place_for_backups_that_is_a_file_is_named() {
        let p = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let file = dest.path().join("backups.txt");
        std::fs::write(&file, b"x").unwrap();
        let out = fake(&mut bin(), p.path())
            .args(["backup", "--no-encrypt", "--to"])
            .arg(&file)
            .output()
            .unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{t}");
        assert!(
            t.contains(&file.display().to_string()) && t.contains("not a folder"),
            "{t}"
        );
    }

    /// The backup stopped in its photos. The question before the restore says so.
    #[test]
    fn restore_asks_knowing_what_the_backup_lacks() {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), None, true);
        let p = phone_dir();
        let out = fake(&mut answering(&["n"]), p.path())
            .arg("restore")
            .arg(&backup)
            .output()
            .unwrap();
        let t = text(&out);
        assert!(
            t.contains("This backup is incomplete: it stopped before it finished. Not in it: photos:DCIM, files:Download."),
            "{t}"
        );
        // Without a question, the answer says why nothing can be restored.
        let out = fake(&mut bin(), p.path())
            .args(["restore", "--yes"])
            .arg(&backup)
            .output()
            .unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(64), "{t}");
        assert!(t.contains("photos:DCIM: not in this backup"), "{t}");
    }

    #[test]
    fn verify_without_the_password_does_not_say_ok() {
        let dest = tempfile::tempdir().unwrap();
        for unplug in [false, true] {
            let backup = make_backup(&dest.path().join(unplug.to_string()), Some("pw"), unplug);
            let out = verify(&backup, &[], None);
            let t = text(&out);
            assert_eq!(out.status.code(), Some(2), "{t}");
            assert!(!t.contains("Backup is OK."), "{t}");
            assert!(
                t.contains("give the password to also check that the backup finished"),
                "{t}"
            );
            let v = json(&verify(&backup, &["--json"], None));
            assert!(v["complete"].is_null() && v["has_report"] == true, "{v}");
        }
    }

    fn restore(backup: &Path, dump: &Path, args: &[&str]) -> Output {
        let p = phone_dir();
        std::fs::write(p.path().join("Download/doc.pdf"), b"the phone's own").unwrap();
        fake(&mut bin(), p.path())
            .env("PHONEHOP_FAKE_DUMP", dump)
            .arg("restore")
            .args(args)
            .arg(backup)
            .output()
            .unwrap()
    }

    #[test]
    fn overwrite_without_a_terminal_needs_yes() {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), None, false);
        for args in [&["--overwrite"][..], &["--overwrite", "--json"][..]] {
            let dump = tempfile::tempdir().unwrap();
            let out = restore(&backup, dump.path(), args);
            let t = text(&out);
            assert_eq!(out.status.code(), Some(64), "{args:?}: {t}");
            assert!(
                t.contains(
                    "--overwrite replaces files on the phone; add --yes to do that without a terminal"
                ),
                "{args:?}: {t}"
            );
            assert_eq!(std::fs::read_dir(dump.path()).unwrap().count(), 0);
            // Nothing else is looked at first: not the phone, and not even the backup.
            let missing = dest.path().join("not-there");
            let out = restore(&missing, dump.path(), args);
            assert!(
                text(&out).contains("--overwrite replaces files"),
                "{args:?}: {}",
                text(&out)
            );
        }
    }

    #[test]
    fn overwrite_with_yes_and_a_plain_restore_run_without_a_terminal() {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), None, false);
        for (args, want) in [
            (&["--overwrite", "--yes"][..], &b"pdf"[..]),
            (&[][..], &b"the phone's own"[..]),
            (&["--json"][..], &b"the phone's own"[..]),
        ] {
            let dump = tempfile::tempdir().unwrap();
            let out = restore(&backup, dump.path(), args);
            assert_eq!(out.status.code(), Some(0), "{args:?}: {}", text(&out));
            let got = std::fs::read(dump.path().join("Download/doc.pdf")).unwrap();
            assert_eq!(got, want, "{args:?}");
        }
    }

    fn mtime(p: &Path) -> u64 {
        std::fs::metadata(p)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn backup_then_restore_through_the_cli() {
        let phone = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), phone.path())
            .args(["backup", "--no-encrypt", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let backup = only_entry(dest.path());

        let empty = tempfile::tempdir().unwrap();
        let dump = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), empty.path())
            .env("PHONEHOP_FAKE_DUMP", dump.path())
            .args(["restore", "--yes"])
            .arg(&backup)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let restored = dump.path().join("DCIM/Camera/a.jpg");
        assert_eq!(std::fs::read(&restored).unwrap(), vec![1u8; 5000]);
        assert_eq!(
            mtime(&restored),
            mtime(&phone.path().join("DCIM/Camera/a.jpg"))
        );
    }

    #[test]
    fn non_interactive_backup_needs_a_password_decision() {
        let phone = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), phone.path())
            .args(["backup", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(64));
        assert!(text(&out).contains("--no-encrypt"));
        assert_eq!(std::fs::read_dir(dest.path()).unwrap().count(), 0);
    }

    #[test]
    fn encrypted_backup_with_password_file_and_env() {
        let phone = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let secrets = tempfile::tempdir().unwrap();
        let pwf = secrets.path().join("pw");
        std::fs::write(&pwf, "correct horse\n").unwrap();
        let out = fake(&mut bin(), phone.path())
            .env("PHONEHOP_TEST_WORK_FACTOR", "1")
            .args(["backup", "--password-file"])
            .arg(&pwf)
            .arg("--to")
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let backup = only_entry(dest.path());
        let header: serde_json::Value =
            serde_json::from_slice(&std::fs::read(backup.join("header.json")).unwrap()).unwrap();
        assert_eq!(header["encrypted"], true);

        let empty = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), empty.path())
            .args(["restore", "--yes"])
            .arg(&backup)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(64));
        assert!(text(&out).contains("encrypted"));

        let out = fake(&mut bin(), empty.path())
            .env("PHONEHOP_PASSWORD", "correct horse")
            .args(["restore", "--yes"])
            .arg(&backup)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    }

    #[test]
    fn json_events_and_usage_errors() {
        let phone = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), phone.path())
            .args(["backup", "--no-encrypt", "--json", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.first().unwrap()["event"], "started");
        assert_eq!(lines.last().unwrap()["event"], "finished");

        let out = fake(&mut bin(), phone.path())
            .env("PHONEHOP_FAKE_SDK", "28")
            .args(["backup", "--no-encrypt", "--only", "calls", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(64));
        assert!(text(&out).contains("Needs Android 12 or newer"));

        let out = bin().args(["backup", "--level", "30"]).output().unwrap();
        assert_eq!(out.status.code(), Some(64));
    }

    #[test]
    fn check_counts_apps_and_lists_them_on_request() {
        let p = phone_dir();
        let extra = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_FAKE_APPS", apps_file(extra.path()))
            .args(["check", "--apps"])
            .output()
            .unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert!(t.contains("1 app,"), "{t}");
        assert!(t.contains("com.example.chat"), "{t}");
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_FAKE_APPS", apps_file(extra.path()))
            .args(["check", "--json"])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["apps"][0]["package"], "com.example.chat");
        assert!(v["apps"][0]["apk_bytes"].as_u64().unwrap() > 0);
    }

    #[test]
    fn check_marks_categories_that_need_a_password() {
        let p = phone_dir();
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_FAKE_ROOT", "adbd")
            .args(["check", "--json"])
            .output()
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let cat = |id: &str| {
            v["categories"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["category"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(cat("appdata")["availability"]["state"], "available");
        assert_eq!(cat("appdata")["needs_password"], true);
        assert_eq!(cat("apps")["needs_password"], false);
        assert_eq!(cat("deviceid")["default_selected"], false);
        let t = text(
            &fake(&mut bin(), p.path())
                .env("PHONEHOP_FAKE_ROOT", "adbd")
                .arg("check")
                .output()
                .unwrap(),
        );
        assert!(t.contains("needs a backup password"), "{t}");
    }

    #[test]
    fn apps_round_trip_through_the_cli() {
        let p = phone_dir();
        let extra = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_FAKE_APPS", apps_file(extra.path()))
            .args([
                "backup",
                "--only",
                "apps,permissions",
                "--no-encrypt",
                "--to",
            ])
            .arg(dest.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        let backup = std::fs::read_dir(dest.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let t = text(&bin().arg("inspect").arg(&backup).output().unwrap());
        assert!(
            t.contains("com.example.chat") && t.contains("1 permissions"),
            "{t}"
        );
        let dump = extra.path().join("installed.json");
        let out = fake(&mut bin(), p.path())
            .env("PHONEHOP_FAKE_DUMP_APPS", &dump)
            .args(["restore", "--yes"])
            .arg(&backup)
            .output()
            .unwrap();
        let t = text(&out);
        assert!(out.status.success(), "{t}");
        assert!(t.contains("Apps") && t.contains("1 done"), "{t}");
        let installed = std::fs::read_to_string(&dump).unwrap();
        assert!(installed.contains("\"com.example.chat\""), "{installed}");
        assert!(
            installed.contains("android.permission.CAMERA"),
            "{installed}"
        );
    }

    #[test]
    fn app_names_that_are_not_there_are_usage_errors() {
        let p = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        for apps in ["com.not.there", "bad name"] {
            let out = fake(&mut bin(), p.path())
                .args(["backup", "--no-encrypt", "--apps", apps, "--to"])
                .arg(dest.path())
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(64), "{apps}: {}", text(&out));
        }
    }
}
