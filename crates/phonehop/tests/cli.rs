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
    fn inspect_and_verify_a_backup() {
        let p = phone_dir();
        let dest = tempfile::tempdir().unwrap();
        let dev = phonehop_core::device::fake::FakeDevice::from_dir(p.path(), 34).unwrap();
        let mut job = phonehop_core::engine::BackupJob::new(&dev, dest.path().to_path_buf());
        job.free_space = |_| Ok(u64::MAX);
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
}
