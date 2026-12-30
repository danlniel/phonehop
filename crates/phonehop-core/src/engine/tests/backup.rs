//! Backups of a whole phone.

use crate::Error;
use crate::engine::{run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::{BackupDir, Manifest, Password};
use crate::model::capability::Reason;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::test_support::{
    CAMERA, CHAT, EVERYTHING, app_phone, camera_phone, job, restore_job, source_phone,
};

#[test]
fn backup_writes_everything_and_reports_done() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    let mut events = Vec::new();
    let (dir, report) = run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
        events.push(e.clone())
    })
    .unwrap();
    for f in [
        "header.json",
        "manifest.json",
        "report.json",
        "checksums.sha256",
        "README.txt",
    ] {
        assert!(dir.join(f).is_file(), "{f}");
    }
    let done: Vec<&str> = report
        .items
        .iter()
        .filter(|i| matches!(i.outcome, Outcome::Done { .. }))
        .map(|i| i.item.as_str())
        .collect();
    let of_people = ["contacts", "calls", "calendar", "messages"];
    assert_eq!(done[..4], of_people);
    assert_eq!(done[4..], ["photos:DCIM", "files:Download"]);
    let skipped: Vec<&str> = report
        .items
        .iter()
        .filter(|i| matches!(i.outcome, Outcome::Skipped { .. }))
        .map(|i| i.item.as_str())
        .collect();
    assert_eq!(
        skipped,
        vec!["appdata", "wifi"],
        "root-only rows, shown with their reason"
    );
    assert_eq!(report.exit_code(), 0);
    assert!(matches!(events.first(), Some(Event::Started { .. })));
    assert!(matches!(events.last(), Some(Event::Finished { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Progress {
            bytes_done: 3000,
            ..
        }
    )));
    // The helper is a temporary file: it comes, runs and goes. It goes only after a
    // look whether it has ended.
    const DEX: &str = "/data/local/tmp/phonehop/helper.dex";
    let of_the_helper = |cmd: &str| {
        cmd == format!("sha256sum {DEX}")
            || cmd == "mkdir -p /data/local/tmp/phonehop"
            || (cmd.starts_with("sh -c ") && cmd.contains("cat >") && cmd.contains(DEX))
            || (cmd.starts_with("sh -c ")
                && cmd.contains("org.phonehop.helper.Main \"$@\"' sh")
                && cmd.contains(&format!("{DEX} export ")))
            || cmd
                == r"pgrep -f '^app_process /system/bin org\.phonehop\.helper\.Main '; echo @end $?"
            || cmd == "rm -rf /data/local/tmp/phonehop"
    };
    for cmd in dev.log() {
        assert!(
            of_the_helper(&cmd)
                || cmd.starts_with("content query ")
                || cmd.starts_with("ls ")
                || cmd.starts_with("du ")
                || (cmd.starts_with("find ") && cmd.contains(" -print0; echo @end "))
                || cmd.starts_with("tar -c")
                || cmd.starts_with("pm list packages")
                || cmd == "getprop sys.boot_completed"
                || cmd == "am get-started-user-state 0",
            "backup must only read: {cmd}"
        );
    }
}

#[test]
fn nothing_selectable_is_a_usage_error() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = FakeDevice::android(28);
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Calls]);
    let err = run_backup(j, &mut |_: &Event| {}).unwrap_err().to_string();
    assert!(err.contains("Needs Android 12 or newer"), "{err}");
}

#[test]
fn not_enough_space_stops_before_creating_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    let mut j = job(&dev, tmp.path());
    j.free_space = |_| Ok(10);
    assert!(matches!(
        run_backup(j, &mut |_: &Event| {}),
        Err(Error::NoSpace { .. })
    ));
    let made: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != ".state") // the test's state folder, not the backup's
        .collect();
    assert!(made.is_empty(), "{made:?}");
}

/// A typo in a rule must not pass for a folder that was left out.
#[test]
fn an_exclude_rule_that_leaves_nothing_out_is_mentioned() {
    let idle = |rules: &[&str], only: Option<Vec<CategoryId>>| {
        let tmp = tempfile::tempdir().unwrap();
        let dev = source_phone();
        dev.put_file("/storage/emulated/0/Movies/big.mp4", &[1; 900], 1);
        // Left out whatever the rules are, so it shows nothing about them.
        dev.put_file("/storage/emulated/0/.thumbnails/t.jpg", &[1; 9], 1);
        let mut j = job(&dev, tmp.path());
        j.excludes = rules.iter().map(|r| r.to_string()).collect();
        j.only = only;
        let mut events = Vec::new();
        run_backup(j, &mut |e: &Event| match e {
            Event::Started { .. } => events.push("started".to_string()),
            Event::Notice { message } => events.push(message.clone()),
            _ => {}
        })
        .unwrap();
        assert_eq!(events.remove(0), "started", "the job starts first");
        events
    };
    let nothing = |rule: &str| format!("the exclude rule `{rule}` left nothing out");
    assert_eq!(
        idle(&["Movis", "Movies", "*.pdf", "DCIM/Camera/*"], None),
        [nothing("Movis")]
    );
    assert_eq!(idle(&["[", ""], None), [nothing("["), nothing("")]);
    assert!(idle(&["Movies/", "DCIM/?amera/a.jpg"], None).is_empty());
    // A rule for something that is not backed up anyway.
    assert_eq!(
        idle(&["*.pdf"], Some(vec![CategoryId::Photos])),
        [nothing("*.pdf")]
    );
    assert_eq!(
        idle(&["*.pdf"], Some(vec![CategoryId::Apps])),
        [nothing("*.pdf")]
    );
}

#[test]
fn excluded_folders_need_no_space_and_are_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.put_file("/storage/emulated/0/Movies/big.mp4", &[1; 900_000], 1);
    dev.put_file("/storage/emulated/0/DCIM/Old/big.jpg", &[1; 900_000], 1);
    let mut j = job(&dev, tmp.path());
    j.excludes = vec!["Movies".into(), "DCIM/Old".into()];
    j.free_space = |_| Ok(500_000);
    let mut total = 0;
    let (_, report) = run_backup(j, &mut |e: &Event| {
        if let Event::Started { total_bytes, .. } = e {
            total = *total_bytes;
        }
    })
    .unwrap();
    assert_eq!(report.exit_code(), 0);
    assert!(total < 500_000, "{total}");
    let movies = report
        .items
        .iter()
        .find(|i| i.item == "photos:Movies")
        .unwrap();
    assert!(
        matches!(&movies.outcome, Outcome::Skipped { reason } if reason == "left out by the exclude rules"),
        "{movies:?}"
    );
    let tars: Vec<String> = dev
        .log()
        .into_iter()
        .filter(|c| c.starts_with("tar "))
        .collect();
    assert!(!tars.iter().any(|c| c.contains("Movies")), "{tars:?}");
    assert!(
        tars.iter().any(|c| c.contains("--exclude ./DCIM/Old ")),
        "{tars:?}"
    );
}

#[test]
fn progress_comes_in_steps_not_per_read() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("v.mp4", 8 * 1024 * 1024)]);
    let mut n = 0;
    let mut count = |e: &Event| {
        if matches!(e, Event::Progress { .. }) {
            n += 1;
        }
    };
    let (backup, _) = run_backup(job(&src, tmp.path()), &mut count).unwrap();
    assert!((1..=10).contains(&n), "backup sent {n} progress events");
    n = 0;
    let target = FakeDevice::android(34);
    let mut count = |e: &Event| {
        if matches!(e, Event::Progress { .. }) {
            n += 1;
        }
    };
    run_restore(restore_job(&target, &backup, None), &mut count).unwrap();
    assert!((1..=10).contains(&n), "restore sent {n} progress events");
}

#[test]
fn an_encrypted_root_backup_holds_apps_data_wifi_and_device_ids() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    let mut j = job(&dev, tmp.path());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(EVERYTHING.to_vec());
    let (dir, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "photos:DCIM",
            "files:Download",
            "apps:com.example.chat",
            "permissions:com.example.chat",
            "appdata:com.example.chat",
            "wifi",
            "deviceid"
        ]
    );
    let d = BackupDir::open(&dir, Some(Password::new("pw"))).unwrap();
    let m: Manifest = d.read_json("manifest.json").unwrap();
    assert_eq!(m.apps.len(), 1, "the store is a system app");
    let a = &m.apps[0];
    assert_eq!(
        (a.key.as_str(), a.version_code, a.installer.as_deref()),
        ("0001", 7, Some("com.android.vending"))
    );
    assert_eq!(a.apks, vec!["base.apk", "split_config.de.apk"]);
    assert_eq!(a.permissions, vec![CAMERA]);
    assert_eq!(a.data_bytes, 5);
    let paths: Vec<&str> = m.parts.iter().map(|p| p.path.as_str()).collect();
    for want in [
        "apps/0001/apk.0001.tar.zst.age",
        "apps/0001/data.0001.tar.zst.age",
        "wifi.0001.tar.zst.age",
        "deviceid.0001.tar.zst.age",
    ] {
        assert!(paths.contains(&want), "{want} in {paths:?}");
    }
    assert!(
        paths.iter().all(|p| !p.contains("example")),
        "no package names leak: {paths:?}"
    );
    assert!(crate::format::verify::verify(&d).unwrap().ok());
    let text = serde_json::to_string(&m).unwrap();
    assert!(
        !text.contains("homepass1") && !text.contains("abcdef0123456789"),
        "no secrets in the manifest"
    );
}

#[test]
fn a_backup_without_password_leaves_secrets_out_and_names_app_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    let (dir, report) = run_backup(job(&dev, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let skipped: Vec<&str> = report
        .items
        .iter()
        .filter(|i| matches!(i.outcome, Outcome::Skipped { .. }))
        .map(|i| i.item.as_str())
        .collect();
    assert_eq!(
        skipped,
        vec!["appdata", "wifi"],
        "device IDs are only backed up when asked for"
    );
    let m: Manifest = BackupDir::open(&dir, None)
        .unwrap()
        .read_json("manifest.json")
        .unwrap();
    assert_eq!(m.apps[0].key, CHAT);
    assert_eq!(m.apps[0].data_bytes, 0);
    let wifi = m
        .categories
        .iter()
        .find(|c| c.category == CategoryId::Wifi)
        .unwrap();
    assert_eq!(
        (wifi.reason, wifi.newer_reason),
        (None, Some(Reason::NeedsPassword))
    );
    assert!(
        m.parts
            .iter()
            .any(|p| p.path == "apps/com.example.chat/apk.0001.tar.zst")
    );
    assert!(m.parts.iter().all(|p| !p.path.starts_with("wifi")));
}

#[test]
fn only_the_apps_asked_for() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = app_phone();
    dev.install_app(FakeApp::new("org.example.notes", 2));
    let mut j = job(&dev, tmp.path());
    j.only = Some(vec![CategoryId::Apps]);
    j.apps = Some(vec!["org.example.notes".into()]);
    let (_, report) = run_backup(j, &mut |_: &Event| {}).unwrap();
    let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(names, vec!["apps:org.example.notes"]);
    let mut j = job(&dev, tmp.path());
    j.apps = Some(vec!["com.not.there".into()]);
    assert!(matches!(
        run_backup(j, &mut |_: &Event| {}),
        Err(Error::Usage(_))
    ));
}
