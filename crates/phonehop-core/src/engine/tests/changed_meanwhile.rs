//! Files that appear on the phone while a restore runs: apps are installed before the folders
//! are sent, and they start to work at once.

use std::path::{Path, PathBuf};

use crate::device::STORAGE_ROOT as R;
use crate::engine::run_restore;
use crate::fake_phone::FakeDevice;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{CHAT, backup_of, chat, restore_job};

const APP: &str = "apps:com.example.chat";
/// An item with one file that both phones can have: chat apps number their files per day.
const FILES: [(&str, &str); 2] = [
    ("photos:DCIM", "DCIM/IMG-WA0000.jpg"),
    (
        "appmedia:com.example.chat",
        "Android/media/com.example.chat/IMG-WA0000.jpg",
    ),
];
const OWN: (&[u8], u64) = (b"new, and only here", 1_700_000_000);

fn old_phone(tmp: &Path) -> PathBuf {
    let d = FakeDevice::android(34);
    d.install_app(chat());
    for (_, file) in FILES {
        d.put_file(&format!("{R}/{file}"), &[7; 20_000], 1_600_000_000);
    }
    backup_of(&d, tmp, None)
}

fn new_phone() -> FakeDevice {
    FakeDevice::android(34).with_serial("NEW01")
}

/// Restores everything; `act` runs when `item` begins.
fn restore_while(target: &FakeDevice, backup: &Path, item: &str, act: impl Fn()) -> Report {
    let mut acted = false;
    let report = run_restore(restore_job(target, backup, None), &mut |e: &Event| {
        if matches!(e, Event::ItemStarted { item: i, .. } if i == item) {
            act();
            acted = true;
        }
    })
    .unwrap();
    assert!(acted, "{item} never began");
    report
}

fn assert_kept(report: &Report, item: &str) {
    let found = report.items.iter().find(|i| i.item == item).unwrap();
    assert!(
        matches!(&found.outcome, Outcome::Done { detail } if detail.contains("1 kept the phone's own")),
        "{found:?}"
    );
}

#[test]
fn a_file_an_app_makes_during_the_installs_is_kept() {
    for (item, file) in FILES {
        let tmp = tempfile::tempdir().unwrap();
        let backup = old_phone(tmp.path());
        let target = new_phone();
        let path = format!("{R}/{file}");
        let report = restore_while(&target, &backup, APP, || {
            target.put_file(&path, OWN.0, OWN.1)
        });
        assert_eq!(target.file(&path).unwrap(), (OWN.0.to_vec(), OWN.1));
        assert_kept(&report, item);
    }
}

/// An earlier restore left the file cut short, so this one may replace it. But an app puts its
/// own there first.
#[test]
fn a_file_cut_short_before_is_the_apps_once_it_wrote_it_anew() {
    for (item, file) in FILES {
        let tmp = tempfile::tempdir().unwrap();
        let backup = old_phone(tmp.path());
        let target = new_phone();
        let path = format!("{R}/{file}");
        let mut first = restore_job(&target, &backup, None);
        let category = item.split(':').next().and_then(CategoryId::from_id);
        first.only = Some(vec![category.unwrap()]);
        target.cut_next_restore_after(12_000);
        target.stay_gone();
        let report = run_restore(first, &mut |_: &Event| {}).unwrap();
        assert!(report.stopped.is_some(), "{report:?}");
        target.come_back();
        let (cut, at) = target.file(&path).unwrap();
        assert!(cut.len() < 20_000);
        // Smaller, and dated as the cut one: only a second look tells them apart.
        let report = restore_while(&target, &backup, APP, || target.put_file(&path, OWN.0, at));
        assert_eq!(target.file(&path).unwrap(), (OWN.0.to_vec(), at), "{item}");
        assert_kept(&report, item);
    }
}

/// The phone restarts after the installs: its storage is gone for a moment, and `find` calls
/// every folder missing. That is no empty phone.
#[test]
fn a_storage_that_is_away_at_the_second_look_is_waited_for() {
    for (item, file) in FILES {
        let tmp = tempfile::tempdir().unwrap();
        let backup = old_phone(tmp.path());
        let target = new_phone();
        let path = format!("{R}/{file}");
        target.put_file(&path, OWN.0, OWN.1);
        let folder = Path::new(&path).parent().unwrap().display().to_string();
        let says = format!("find: {folder}: No such file or directory");
        let report = restore_while(&target, &backup, item, || {
            target.fail_next(&format!("find {folder}"), 1, &says);
            target.has_no_storage_for(1);
        });
        assert_eq!(target.file(&path).unwrap(), (OWN.0.to_vec(), OWN.1));
        assert_kept(&report, item);
    }
}

/// `Android` holds the private folders of all apps: only the app's own folder is looked at.
#[test]
fn a_restore_never_lists_all_of_android() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = old_phone(tmp.path());
    let target = new_phone();
    run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let log = target.log();
    let of_android = |c: &&String| c.starts_with(&format!("find {R}/Android"));
    let lists: Vec<&String> = log.iter().filter(of_android).collect();
    let own = format!("find {R}/Android/media/{CHAT} ");
    assert!(!lists.is_empty());
    assert!(lists.iter().all(|c| c.starts_with(&own)), "{lists:?}");
}
