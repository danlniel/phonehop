use std::process::Command;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_phonehop"));
    c.env_remove("PHONEHOP_PASSWORD").env(
        "PHONEHOP_STATE_DIR",
        std::env::temp_dir().join("phonehop-test-state"),
    );
    c
}

#[test]
fn version_flag_prints_name_and_version() {
    let out = bin().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "phonehop 0.1.0"
    );
}

#[test]
fn usage_errors_exit_64() {
    let out = bin().arg("frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(64));
}

#[test]
fn a_path_that_is_not_a_backup_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let wrong = dir.path().join("not-a-backup");
    for cmd in ["verify", "inspect", "restore"] {
        let out = bin().arg(cmd).arg(&wrong).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(64), "{cmd}: {err}");
        assert!(err.contains("not-a-backup"), "{cmd}: {err}");
    }
}

#[cfg(feature = "fake")]
mod with_fake_phone {
    use super::*;
    use std::path::Path;
    use std::process::Output;

    fn text(o: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }

    pub fn phone_dir() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("DCIM/Camera")).unwrap();
        std::fs::write(d.path().join("DCIM/Camera/a.jpg"), vec![1u8; 5000]).unwrap();
        std::fs::create_dir_all(d.path().join("Download")).unwrap();
        std::fs::write(d.path().join("Download/doc.pdf"), b"pdf").unwrap();
        d
    }

    pub fn fake<'a>(cmd: &'a mut Command, dir: &Path) -> &'a mut Command {
        cmd.env("PHONEHOP_FAKE_DEVICE", dir)
    }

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
    fn inspect_and_verify_a_backup() {
        let p = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let dev = phonehop_core::device::fake::FakeDevice::from_dir(p.path(), 34).unwrap();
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

    fn only_entry(dir: &Path) -> std::path::PathBuf {
        let mut it = std::fs::read_dir(dir).unwrap();
        let p = it.next().unwrap().unwrap().path();
        assert!(it.next().is_none());
        p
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
            .env("PHONEHOP_TEST_WORK_FACTOR", "10")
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
            .args(["backup", "--no-encrypt", "--only", "contacts", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(64));
        assert!(text(&out).contains("Coming in a later version"));

        let out = bin().args(["backup", "--level", "30"]).output().unwrap();
        assert_eq!(out.status.code(), Some(64));
    }
}
