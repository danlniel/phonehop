//! Files that appear on the phone while a restore runs: apps are installed before the folders
//! are sent, and they start to work at once.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use crate::Result;
use crate::category::shared_storage::list_files;
use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, STORAGE_ROOT as R, SinkStream, SourceStream};
use crate::engine::run_restore;
use crate::fake_phone::FakeDevice;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::phone::{DeviceInfo, RootMode};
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

/// The folder on the phone.
fn folder(file: &str) -> String {
    format!("{R}/{}", file.rsplit_once('/').unwrap().0)
}

/// What a hook gets to see while phonehop waits for a lost phone.
const WAITS: &str = "(waits for the phone)";

/// A phone on which something happens right before a command.
struct Hooked<'a, F: FnMut(&str) + Send> {
    dev: &'a FakeDevice,
    hook: Mutex<F>,
}

impl<'a, F: FnMut(&str) + Send> Hooked<'a, F> {
    fn new(dev: &'a FakeDevice, hook: F) -> Self {
        let hook = Mutex::new(hook);
        Hooked { dev, hook }
    }

    fn before(&self, what: &str) {
        (self.hook.lock().unwrap())(what);
    }
}

impl<F: FnMut(&str) + Send> Device for Hooked<'_, F> {
    fn info(&self) -> &DeviceInfo {
        self.dev.info()
    }
    fn run(&self, cmd: &Cmd) -> Result<CmdOutput> {
        self.before(&cmd.render());
        self.dev.run(cmd)
    }
    fn run_within(&self, cmd: &Cmd, limit: Duration) -> Result<Option<CmdOutput>> {
        self.before(&cmd.render());
        self.dev.run_within(cmd, limit)
    }
    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>> {
        self.before(&cmd.render());
        self.dev.read_stream(cmd)
    }
    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>> {
        self.before(&cmd.render());
        self.dev.write_stream(cmd)
    }
    fn root_answers(&self, how: RootMode) -> Result<bool> {
        self.dev.root_answers(how)
    }
    fn wait_until_back(&self, timeout: Duration) -> Result<()> {
        self.before(WAITS);
        self.dev.wait_until_back(timeout)
    }
}

/// Restores only the kind of `item`, from a phone with a hook.
fn restore_hooked(dev: &dyn Device, backup: &Path, item: &str) -> Report {
    let phone = new_phone();
    let mut j = restore_job(&phone, backup, None);
    j.device = dev;
    j.only = Some(vec![category(item)]);
    run_restore(j, &mut |_: &Event| {}).unwrap()
}

fn category(item: &str) -> CategoryId {
    item.split(':')
        .next()
        .and_then(CategoryId::from_id)
        .unwrap()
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
        first.only = Some(vec![category(item)]);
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
        let folder = folder(file);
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

/// Before a folder is sent, its checksums are checked: that can take minutes. The first thing
/// phonehop asks the phone after that is whether it takes files.
#[test]
fn a_file_an_app_makes_while_the_checksums_are_checked_is_kept() {
    for (item, file) in FILES {
        let tmp = tempfile::tempdir().unwrap();
        let backup = old_phone(tmp.path());
        let target = new_phone();
        let path = format!("{R}/{file}");
        target.put_file(&format!("{}/other.jpg", folder(file)), b"other", 1);
        let began = AtomicBool::new(false);
        let mut made = false;
        let report = {
            let dev = Hooked::new(&target, |cmd: &str| {
                if !made && began.load(Relaxed) && cmd.starts_with("getprop") {
                    target.put_file(&path, OWN.0, OWN.1);
                    made = true;
                }
            });
            let mut j = restore_job(&target, &backup, None);
            j.device = &dev;
            run_restore(j, &mut |e: &Event| {
                if matches!(e, Event::ItemStarted { item: i, .. } if i == item) {
                    began.store(true, Relaxed);
                }
            })
            .unwrap()
        };
        assert!(made);
        assert_eq!(
            target.file(&path).unwrap(),
            (OWN.0.to_vec(), OWN.1),
            "{item}"
        );
        assert_kept(&report, item);
    }
}

/// The phone is lost before the first file goes out. Its user has it in hand meanwhile.
#[test]
fn a_file_an_app_makes_while_phonehop_waits_for_the_phone_is_kept() {
    for (item, file) in FILES {
        let tmp = tempfile::tempdir().unwrap();
        let backup = old_phone(tmp.path());
        let target = new_phone();
        let path = format!("{R}/{file}");
        target.put_file(&format!("{}/other.jpg", folder(file)), b"other", 1);
        // The list of the subfolders ends a look: the first look is before the job.
        let ends_look = format!("find {} -type d", folder(file));
        let (mut looks, mut waits) = (0, 0);
        let report = {
            let dev = Hooked::new(&target, |cmd: &str| {
                if looks == 2 {
                    looks += 1;
                    target.disconnect_next(1);
                }
                if cmd.starts_with(&ends_look) {
                    looks += 1;
                }
                if cmd == WAITS {
                    waits += 1;
                    target.put_file(&path, OWN.0, OWN.1);
                }
            });
            restore_hooked(&dev, &backup, item)
        };
        assert_eq!(waits, 1);
        assert_eq!(
            target.file(&path).unwrap(),
            (OWN.0.to_vec(), OWN.1),
            "{item}"
        );
        assert_kept(&report, item);
    }
}

/// The storage stops while `find` looks. It is back when phonehop asks, or only after a wait.
/// What `find` could not see is no missing file: neither all of the folder nor a part of it.
#[test]
fn a_storage_that_stops_during_a_look_hides_no_file() {
    for (item, file) in FILES {
        for whole_folder in [true, false] {
            for back_at_once in [true, false] {
                let tmp = tempfile::tempdir().unwrap();
                let backup = old_phone(tmp.path());
                let target = new_phone();
                let path = format!("{R}/{file}");
                target.put_file(&path, OWN.0, OWN.1);
                let folder = folder(file);
                target.put_file(&format!("{folder}/a.jpg"), b"other", 1);
                let (seen, missing) = match whole_folder {
                    true => (String::new(), folder.clone()),
                    false => (format!("5 1 {folder}/a.jpg//\n"), path.clone()),
                };
                let says = format!("find: '{missing}': No such file or directory\n");
                let looks_at = format!("find {folder} -type f");
                let (mut looks, mut away) = (0, false);
                let dev = Hooked::new(&target, |cmd: &str| {
                    let looks_now = cmd.starts_with(&looks_at);
                    looks += u32::from(looks_now);
                    if looks == 2 && looks_now {
                        away = true;
                    }
                    if cmd == WAITS {
                        away = false;
                    }
                    if away && looks_now {
                        target.answer_next("find", 1, &seen, &says);
                        target.has_no_storage_for(u32::from(!back_at_once));
                        away = !back_at_once;
                    }
                });
                let report = restore_hooked(&dev, &backup, item);
                let there = target.file(&path).unwrap();
                let case = format!("{item}, {whole_folder}, {back_at_once}");
                assert_eq!(there, (OWN.0.to_vec(), OWN.1), "{case}");
                assert_kept(&report, item);
            }
        }
    }
}

/// An app deletes a file while phonehop looks, as chat apps do: so phonehop looks once more.
/// The storage stops during that look. What the first one saw is still there.
#[test]
fn a_storage_that_stops_after_a_look_with_gaps_hides_no_file() {
    for (item, file) in FILES {
        for whole_folder in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let backup = old_phone(tmp.path());
            let target = new_phone();
            let path = format!("{R}/{file}");
            let folder = folder(file);
            target.put_file(&path, OWN.0, OWN.1);
            target.put_file(&format!("{folder}/a.jpg"), b"other", 1);
            let thumb = format!("{folder}/thumb.jpg");
            target.put_file(&thumb, b"t", 1);
            let (seen, missing) = match whole_folder {
                true => (String::new(), folder.clone()),
                false => (format!("5 1 {folder}/a.jpg//\n"), path.clone()),
            };
            let says = format!("find: '{missing}': No such file or directory\n");
            let looks_at = format!("find {folder} -type f");
            let mut looks = 0;
            let report = {
                let dev = Hooked::new(&target, |cmd: &str| {
                    if cmd.starts_with(&looks_at) {
                        looks += 1;
                        match looks {
                            2 => target.vanishes_while_listed(&thumb),
                            3 => target.answer_next("find", 1, &seen, &says),
                            _ => {}
                        }
                    }
                });
                restore_hooked(&dev, &backup, item)
            };
            assert!(looks >= 3);
            let there = target.file(&path).unwrap();
            assert_eq!(there, (OWN.0.to_vec(), OWN.1), "{item}, {whole_folder}");
            assert_kept(&report, item);
        }
    }
}

/// Every look at the folder of a busy app finds a file gone: that is no lost phone, and the
/// rest of the backup still goes there.
#[test]
fn a_folder_in_which_files_always_vanish_is_restored() {
    for (item, file) in FILES {
        let tmp = tempfile::tempdir().unwrap();
        let backup = old_phone(tmp.path());
        let target = new_phone();
        let folder = folder(file);
        for n in 0..50 {
            target.put_file(&format!("{folder}/t{n}"), b"t", 1);
        }
        let looks_at = format!("find {folder} -type f");
        let (mut looks, mut waits) = (0, 0);
        let report = {
            let dev = Hooked::new(&target, |cmd: &str| {
                waits += u32::from(cmd == WAITS);
                if cmd.starts_with(&looks_at) {
                    target.vanishes_while_listed(&format!("{folder}/t{looks}"));
                    looks += 1;
                }
            });
            restore_hooked(&dev, &backup, item)
        };
        assert_eq!(waits, 0);
        assert_eq!(report.exit_code(), 0, "{report:?}");
        assert_eq!(target.file(&format!("{R}/{file}")).unwrap().0.len(), 20_000);
    }
}

/// The phone refuses the second look, or is lost for good. That is no empty folder, and a file
/// that an earlier restore left cut short is still finished by the next one.
#[test]
fn a_second_look_that_fails_replaces_and_forgets_nothing() {
    for (item, file) in FILES {
        for lost in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let backup = old_phone(tmp.path());
            let target = new_phone();
            let path = format!("{R}/{file}");
            let own = format!("{}/ZZZ.jpg", folder(file));
            target.put_file(&own, OWN.0, OWN.1);
            let mut first = restore_job(&target, &backup, None);
            first.only = Some(vec![category(item)]);
            target.cut_next_restore_after(12_000);
            target.stay_gone();
            run_restore(first, &mut |_: &Event| {}).unwrap();
            target.come_back();
            let cut = target.file(&path).unwrap();
            assert!(cut.0.len() < 20_000);
            let report = restore_while(&target, &backup, item, || {
                if lost {
                    target.stay_gone();
                    target.disconnect_next(1);
                } else {
                    let says = format!("find: {}/x: Permission denied", folder(file));
                    target.fail_next(&format!("find {}", folder(file)), 1, &says);
                }
            });
            target.come_back();
            let failed = report.items.iter().find(|i| i.item == item).unwrap();
            assert!(
                matches!(failed.outcome, Outcome::Failed { .. }),
                "{failed:?}"
            );
            assert_eq!(target.file(&path).unwrap(), cut, "{item}, {lost}");
            let last = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {});
            assert_eq!(last.unwrap().exit_code(), 0);
            assert_eq!(target.file(&path).unwrap().0.len(), 20_000);
            assert_eq!(target.file(&own).unwrap().0, OWN.0);
        }
    }
}

/// The first try sends a file and breaks; the second one loses the phone before it sends
/// anything. The third one still knows what the phone had before the first.
#[test]
fn what_the_phone_had_outlives_a_try_that_breaks_early() {
    let tmp = tempfile::tempdir().unwrap();
    let d = FakeDevice::android(34);
    for (name, byte) in [("a.jpg", 1), ("b.jpg", 2)] {
        d.put_file(&format!("{R}/DCIM/{name}"), &[byte; 20_000], 1_600_000_000);
    }
    let backup = backup_of(&d, tmp.path(), None);
    let target = new_phone();
    let own = format!("{R}/DCIM/b.jpg");
    target.put_file(&own, OWN.0, OWN.1);
    target.cut_next_restore_after(12_000);
    let mut waits = 0;
    let report = {
        let dev = Hooked::new(&target, |cmd: &str| {
            waits += u32::from(cmd == WAITS);
            if waits == 1 && cmd.starts_with("date") {
                target.disconnect_next(1);
            }
        });
        restore_hooked(&dev, &backup, "photos:DCIM")
    };
    assert_eq!(waits, 2);
    assert_eq!(target.file(&own).unwrap().0, OWN.0);
    let whole = target.file(&format!("{R}/DCIM/a.jpg")).unwrap();
    assert_eq!(whole.0.len(), 20_000);
    assert_kept(&report, "photos:DCIM");
}

/// An older phone told `Äa` and `äa` apart, the new one does not. What the first folder put
/// there is the backup's, not the phone's own.
#[test]
fn a_file_of_this_restore_is_not_called_the_phones_own() {
    let tmp = tempfile::tempdir().unwrap();
    let d = FakeDevice::android(28);
    d.put_file(&format!("{R}/Äa/fd"), b"a file", 1_600_000_000);
    d.put_file(&format!("{R}/äa/fd/in.txt"), b"in a folder", 1_600_000_000);
    let backup = backup_of(&d, tmp.path(), None);
    let target = new_phone();
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let warnings: Vec<&String> = report.items.iter().flat_map(|i| &i.warnings).collect();
    let says = |what: &str| warnings.iter().any(|w| w.contains(what));
    assert!(says("the backup has Äa/fd as a file"), "{warnings:?}");
    assert!(!says("the phone's own"), "{warnings:?}");
}

/// An earlier restore left `z.jpg` cut short. This one sends `a.jpg` and loses the phone, and
/// meanwhile an app writes a `z.jpg` of its own: that is not the one cut short any more.
#[test]
fn a_file_cut_short_before_and_written_anew_between_two_tries_is_the_apps() {
    let tmp = tempfile::tempdir().unwrap();
    let d = FakeDevice::android(34);
    for (name, byte) in [("a.jpg", 1), ("z.jpg", 2)] {
        d.put_file(&format!("{R}/DCIM/{name}"), &[byte; 20_000], 1_600_000_000);
    }
    let backup = backup_of(&d, tmp.path(), None);
    let target = new_phone();
    let [a, z] = ["a.jpg", "z.jpg"].map(|name| format!("{R}/DCIM/{name}"));
    target.cut_next_restore_after(34_000);
    target.stay_gone();
    restore_hooked(&target, &backup, "photos:DCIM");
    target.come_back();
    assert!(target.file(&z).unwrap().0.len() < 20_000);
    // The user deleted this one, so it is sent once more, before the other.
    target.vanishes_while_listed(&a);
    list_files(&target, &["DCIM".into()]).unwrap();
    assert!(target.file(&a).is_none());
    target.cut_next_restore_after(12_000);
    let mut waits = 0;
    let report = {
        let dev = Hooked::new(&target, |cmd: &str| {
            if cmd == WAITS {
                waits += 1;
                target.put_file(&z, OWN.0, OWN.1);
            }
        });
        restore_hooked(&dev, &backup, "photos:DCIM")
    };
    assert_eq!(waits, 1);
    assert_eq!(target.file(&z).unwrap(), (OWN.0.to_vec(), OWN.1));
    assert_eq!(target.file(&a).unwrap().0.len(), 20_000);
    assert_kept(&report, "photos:DCIM");
}

/// The phone has a file where the backup has a folder, and a folder where it has a file. A try
/// that comes after one that broke still knows both.
#[test]
fn what_is_in_the_way_is_still_known_after_a_try_that_broke() {
    let tmp = tempfile::tempdir().unwrap();
    let d = FakeDevice::android(34);
    for name in ["a.jpg", "b.jpg", "sub/x.jpg", "zfile"] {
        d.put_file(&format!("{R}/DCIM/{name}"), &[7; 20_000], 1_600_000_000);
    }
    let backup = backup_of(&d, tmp.path(), None);
    let target = new_phone();
    let own = [format!("{R}/DCIM/sub"), format!("{R}/DCIM/zfile/mine.jpg")];
    for path in &own {
        target.put_file(path, OWN.0, OWN.1);
    }
    target.cut_next_restore_after(12_000);
    let report = restore_hooked(&target, &backup, "photos:DCIM");
    for path in &own {
        assert_eq!(target.file(path).unwrap().0, OWN.0, "{report:?}");
    }
    assert_eq!(
        target.file(&format!("{R}/DCIM/b.jpg")).unwrap().0.len(),
        20_000
    );
}
