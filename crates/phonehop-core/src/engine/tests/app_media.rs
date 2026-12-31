//! App media: what apps keep in `Android/media`, such as the photos of a chat app.

use std::path::{Path, PathBuf};

use super::newer_backup::edit;
use crate::Error;
use crate::category::shared_storage::Conflict;
use crate::device::STORAGE_ROOT as R;
use crate::engine::{BackupJob, run_backup, run_restore};
use crate::fake_phone::{FakeApp, FakeDevice};
use crate::format::verify::verify;
use crate::format::{BackupDir, Manifest, Password};
use crate::model::capability::Reason;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{ItemReport, Outcome, Report};
use crate::test_support::{CHAT, backup_of, chat, job, restore_job, source_phone, without_android};

const CHAT_ITEM: &str = "appmedia:com.example.chat";

const PHOTO: &str = "Chat/Media/Chat Images/IMG-1.jpg";

fn media(package: &str, rel: &str) -> String {
    format!("{R}/Android/media/{package}/{rel}")
}

/// A phone without root, with a chat app that keeps a photo in its media folder.
fn chat_phone(sdk: u32) -> FakeDevice {
    let d = FakeDevice::android(sdk);
    d.install_app(chat());
    d.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
    d.put_file(&media(CHAT, PHOTO), b"from a friend", 1_600_000_002);
    d
}

fn item<'a>(report: &'a Report, name: &str) -> &'a ItemReport {
    let found = report.items.iter().find(|i| i.item == name);
    found.unwrap_or_else(|| panic!("{name} in {report:?}"))
}

fn is_done(report: &Report, name: &str) -> bool {
    matches!(item(report, name).outcome, Outcome::Done { .. })
}

fn manifest(backup: &Path) -> Manifest {
    BackupDir::open(backup, None).unwrap().manifest().unwrap()
}

/// Audit A1-01: the photos of a chat app were in no backup, and nothing said so.
#[test]
fn app_media_is_backed_up_and_restored_without_root() {
    for sdk in [28, 29, 30, 34, 36] {
        let tmp = tempfile::tempdir().unwrap();
        let (backup, report) =
            run_backup(job(&chat_phone(sdk), tmp.path()), &mut |_: &Event| {}).unwrap();
        assert!(is_done(&report, CHAT_ITEM), "{sdk}");
        assert_eq!(report.exit_code(), 0);
        let series: Vec<String> = manifest(&backup)
            .series()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(
            series.contains(&"appmedia/com.example.chat".to_string()),
            "{series:?}"
        );
        let target = FakeDevice::android(sdk).with_serial("NEW01");
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert!(is_done(&report, CHAT_ITEM), "{sdk}");
        assert_eq!(
            target.file(&media(CHAT, PHOTO)),
            Some((b"from a friend".to_vec(), 1_600_000_002)),
            "{sdk}"
        );
    }
}

/// A name that Android 11 and later refuse is changed below the folder of an app, too.
#[test]
fn app_media_gets_a_name_that_the_phone_takes() {
    let tmp = tempfile::tempdir().unwrap();
    let old = chat_phone(29);
    old.put_file(&media(CHAT, "Chat: 1/a.jpg"), b"a", 1_600_000_003);
    let backup = backup_of(&old, tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    for says in ["2 files restored", "0 files restored (0.0 MB), 2 already"] {
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        let chat = item(&report, CHAT_ITEM);
        let Outcome::Done { detail } = &chat.outcome else {
            panic!("{chat:#?}");
        };
        assert!(detail.starts_with(says), "{detail}");
        let folder = "Android/media/com.example.chat/Chat";
        let is_told = |w: &&String| w.starts_with(&format!("{folder}: 1 is now {folder}_ 1-"));
        assert_eq!(chat.warnings.iter().filter(is_told).count(), 1, "{chat:#?}");
        let has = target.paths_under(&media(CHAT, "")[..media(CHAT, "").len() - 1]);
        let files = has.iter().filter_map(|path| target.file(path));
        let data: Vec<Vec<u8>> = files.map(|(data, _)| data).collect();
        assert_eq!(data.len(), 2, "{has:#?}");
        assert!(data.contains(&b"a".to_vec()), "{has:#?}");
    }
}

/// A phone without the folder has no app media, and that is no error.
#[test]
fn a_phone_without_app_media_backs_up_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    assert!(
        manifest(&backup)
            .series()
            .iter()
            .all(|(s, _)| s.starts_with("media/"))
    );
}

/// The phone does not let phonehop look into the folder.
fn refuses(d: &FakeDevice) {
    let path = format!("{R}/Android/media");
    let says = format!("find: {path}: Permission denied");
    d.fail_next(&format!("find {path} -mindepth"), 1, &says);
}

fn backed_up(j: BackupJob<'_>) -> (PathBuf, Report) {
    run_backup(j, &mut |_: &Event| {}).unwrap()
}

/// Another app with media: one that came with the phone, so `list_apps` does not have it.
fn with_gallery(d: &FakeDevice) {
    let mut gallery = FakeApp::new("com.maker.gallery", 1);
    gallery.system = true;
    d.install_app(gallery);
    d.put_file(&media("com.maker.gallery", "edit.jpg"), b"edited", 5);
}

#[test]
fn a_phone_that_refuses_app_media_backs_up_the_rest_and_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    refuses(&d);
    let (backup, report) = backed_up(job(&d, tmp.path()));
    let why = "This phone doesn't let phonehop read it";
    let skipped = Outcome::Skipped { reason: why.into() };
    assert_eq!(item(&report, "appmedia").outcome, skipped);
    assert!(is_done(&report, "photos:DCIM"));
    let m = manifest(&backup);
    let of = |r: &&crate::format::CategoryRecord| r.category == CategoryId::AppMedia;
    let record = m.categories.iter().find(of).unwrap();
    assert_eq!(
        (record.included, record.why()),
        (false, Some(Reason::NotReadable))
    );
}

/// Asked for by name: a script must see that it is missing.
#[test]
fn app_media_asked_for_by_name_and_refused_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    refuses(&d);
    let mut j = job(&d, tmp.path());
    j.only = Some(vec![CategoryId::Photos, CategoryId::AppMedia]);
    let (_, report) = backed_up(j);
    assert_eq!(report.exit_code(), 2, "{report:?}");
    refuses(&d);
    let mut j = job(&d, tmp.path());
    j.only = Some(vec![CategoryId::AppMedia]);
    let err = run_backup(j, &mut |_: &Event| {}).unwrap_err().to_string();
    assert!(err.contains("doesn't let phonehop read it"), "{err}");
}

#[test]
fn only_app_media_and_only_these_apps() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    with_gallery(&d);
    d.install_app(FakeApp::new("org.no.media", 1));
    let mut names = Vec::new();
    for apps in [
        None,
        Some(vec!["com.maker.gallery"]),
        Some(vec![CHAT, "org.no.media"]),
    ] {
        let mut j = job(&d, tmp.path());
        j.only = Some(vec![CategoryId::AppMedia]);
        j.apps = apps.map(|a| a.into_iter().map(str::to_string).collect());
        let (_, report) = backed_up(j);
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let items = report.items.iter();
        names.push(items.map(|i| i.item.clone()).collect::<Vec<_>>());
        if let Some(none) = report.items.iter().find(|i| i.item.ends_with("no.media")) {
            assert!(
                matches!(none.outcome, Outcome::Skipped { .. }),
                "{report:?}"
            );
        }
    }
    let gallery = "appmedia:com.maker.gallery";
    assert_eq!(
        names,
        [
            vec![CHAT_ITEM, gallery],
            vec![gallery],
            vec!["appmedia:org.no.media", CHAT_ITEM],
        ]
    );
    for only in [CategoryId::AppMedia, CategoryId::Apps] {
        let mut j = job(&d, tmp.path());
        j.only = Some(vec![only]);
        j.apps = Some(vec!["org.not.there".into()]);
        let err = run_backup(j, &mut |_: &Event| {}).unwrap_err();
        assert!(matches!(err, Error::Usage(_)), "{err:?}");
    }
}

#[test]
fn a_restore_of_only_these_apps_takes_only_their_media() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    with_gallery(&d);
    let backup = backup_of(&d, tmp.path(), None);
    let restore = |apps: &str, only: Option<Vec<CategoryId>>| {
        let target = FakeDevice::android(34).with_serial("NEW01");
        let mut j = restore_job(&target, &backup, None);
        j.apps = Some(vec![apps.into()]);
        j.only = only;
        run_restore(j, &mut |_: &Event| {}).map(|_| {
            [(CHAT, PHOTO), ("com.maker.gallery", "edit.jpg")]
                .map(|(app, file)| target.exists(&media(app, file)))
        })
    };
    assert_eq!(restore(CHAT, None).unwrap(), [true, false]);
    assert_eq!(restore("com.maker.gallery", None).unwrap(), [false, true]);
    for (app, only) in [
        ("org.not.there", None),
        ("com.maker.gallery", Some(vec![CategoryId::Apps])),
    ] {
        let err = restore(app, only).unwrap_err();
        assert!(matches!(err, Error::Usage(_)), "{err:?}");
    }
}

/// The names of the files on the computer must not tell which chat app somebody uses.
#[test]
fn an_encrypted_backup_numbers_app_media() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    with_gallery(&d);
    let mut j = job(&d, tmp.path());
    j.password = Some(Password::new("pw"));
    j.work_factor = Some(10);
    j.only = Some(vec![CategoryId::AppMedia]);
    let (backup, _) = backed_up(j);
    let dir = BackupDir::open(&backup, Some(Password::new("pw"))).unwrap();
    let parts = dir.manifest().unwrap().parts;
    let paths: Vec<&str> = parts.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "appmedia/0001.0001.tar.zst.age",
            "appmedia/0002.0001.tar.zst.age"
        ]
    );
    assert!(verify(&dir).unwrap().ok());
    let target = FakeDevice::android(34).with_serial("NEW01");
    let report = run_restore(
        restore_job(&target, &backup, Some("pw")),
        &mut |_: &Event| {},
    )
    .unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(target.exists(&media(CHAT, PHOTO)));
}

#[test]
fn exclude_rules_apply_to_app_media() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    with_gallery(&d);
    d.put_file(&media(CHAT, "Chat/Databases/old.crypt"), b"old", 1);
    let mut j = job(&d, tmp.path());
    j.excludes = vec![
        "Android/media/com.example.chat/Chat/Databases".into(),
        "Android/media/com.maker.gallery".into(),
    ];
    let mut notices = 0;
    let (backup, report) = run_backup(j, &mut |e: &Event| {
        notices += usize::from(matches!(e, Event::Notice { .. }));
    })
    .unwrap();
    assert_eq!(notices, 0, "both rules left something out");
    let gallery = &item(&report, "appmedia:com.maker.gallery").outcome;
    assert!(matches!(gallery, Outcome::Skipped { .. }), "{report:?}");
    let target = FakeDevice::android(34).with_serial("NEW01");
    run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert!(target.exists(&media(CHAT, PHOTO)));
    assert!(!target.exists(&media(CHAT, "Chat/Databases/old.crypt")));
}

/// So that the app is there when its files come.
#[test]
fn app_media_is_restored_after_the_apps() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&chat_phone(34), tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let at = |name: &str| report.items.iter().position(|i| i.item == name).unwrap();
    assert!(at("apps:com.example.chat") < at(CHAT_ITEM), "{report:?}");
    assert_eq!(item(&report, CHAT_ITEM).warnings, Vec::<String>::new());
}

#[test]
fn media_of_an_app_that_is_not_on_the_phone_is_restored_with_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&chat_phone(34), tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::AppMedia]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert!(target.exists(&media(CHAT, PHOTO)));
    let warnings = &item(&report, CHAT_ITEM).warnings;
    assert_eq!(
        warnings,
        &["the app is not on this phone: install it before you open its media"]
    );
}

/// The chat app on the new phone has files of its own already.
#[test]
fn what_the_app_has_on_the_new_phone_is_kept_unless_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&chat_phone(34), tmp.path(), None);
    for (conflict, want) in [
        (Conflict::KeepPhone, &b"mine"[..]),
        (Conflict::Overwrite, b"from a friend"),
    ] {
        let target = FakeDevice::android(34).with_serial("NEW01");
        target.install_app(chat());
        target.put_file(&media(CHAT, PHOTO), b"mine", 9);
        let mut j = restore_job(&target, &backup, None);
        j.conflict = conflict;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        assert_eq!(target.file(&media(CHAT, PHOTO)).unwrap().0, want);
    }
}

/// An edited backup must not write one app's files into another app's folder, or elsewhere.
#[test]
fn app_media_stays_in_the_folder_of_its_app() {
    let tmp = tempfile::tempdir().unwrap();
    for (series, category) in [
        ("appmedia/com.other.app", "appmedia"),
        ("appmedia/..", "appmedia"),
        ("appmedia/com.example.chat", "files"),
        ("media/Android", "appmedia"),
    ] {
        let backup = backup_of(&chat_phone(34), tmp.path(), None);
        edit(&backup, "manifest.json", |m| {
            let parts = m["parts"].as_array_mut().unwrap();
            let part = parts
                .iter_mut()
                .find(|p| p["series"] == "appmedia/com.example.chat");
            let part = part.unwrap();
            part["series"] = series.into();
            part["newer_category"] = category.into();
        });
        let target = FakeDevice::android(34).with_serial("NEW01");
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        let media = report.items.iter().filter(|i| i.item != "media-scan");
        let not_done = media.filter(|i| !matches!(i.outcome, Outcome::Done { .. }));
        assert_eq!(not_done.count(), 1, "{series}: {report:?}");
        assert!(!target.exists(&format!("{R}/Android/media")), "{series}");
        assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")), "{series}");
        std::fs::remove_dir_all(&backup).unwrap();
    }
}

#[test]
fn a_new_phone_that_refuses_app_media_gets_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&chat_phone(34), tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let folder = format!("{R}/Android/media/{CHAT}");
    let says = format!("find: {folder}: Permission denied");
    target.fail_next(&format!("find {folder}"), 1, &says);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 2, "{report:?}");
    let error = &item(&report, CHAT_ITEM).outcome;
    assert!(
        matches!(error, Outcome::Failed { error } if error.contains("Permission denied")),
        "{report:?}"
    );
    assert!(is_done(&report, "photos:DCIM") && is_done(&report, "apps:com.example.chat"));
}

/// Nothing is sent to a folder that the phone refuses, so it needs no room there either.
#[test]
fn app_media_that_the_phone_refuses_needs_no_space() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    d.put_file(&media(CHAT, "big.mp4"), &[1; 3_000_000], 1);
    let backup = backup_of(&d, tmp.path(), None);
    let total = |refuses: bool, free_kb: u64| {
        let target = FakeDevice::android(34).with_serial("NEW01");
        let mut j = restore_job(&target, &backup, None);
        target.set_free_kb(j.space_reserve / 1024 + free_kb);
        j.device = &target;
        if refuses {
            let folder = format!("{R}/Android/media/{CHAT}");
            let says = format!("find: {folder}: Permission denied");
            target.fail_next(&format!("find {folder}"), 1, &says);
        }
        let mut total = 0;
        let report = run_restore(j, &mut |e: &Event| {
            if let Event::Started { total_bytes, .. } = e {
                total = *total_bytes;
            }
        })?;
        assert_eq!(is_done(&report, CHAT_ITEM), !refuses, "{report:?}");
        assert!(is_done(&report, "photos:DCIM"), "{report:?}");
        Ok::<u64, crate::Error>(total)
    };
    assert!(total(false, 1000).is_err());
    let (all, rest) = (total(false, 100_000).unwrap(), total(true, 1000).unwrap());
    assert!(all > rest + 3_000_000, "{all} {rest}");
}

/// The folder in the restore log is the app's: a file of another app stays the user's.
#[test]
fn app_media_that_was_cut_short_is_finished_by_the_next_run() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    let video = vec![7u8; 40_000];
    d.put_file(&media(CHAT, "Chat/v.mp4"), &video, 1_600_000_003);
    let mut j = job(&d, tmp.path());
    j.only = Some(vec![CategoryId::AppMedia]);
    let (backup, _) = backed_up(j);
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.install_app(chat());
    target.cut_next_restore_after(30_000);
    target.stay_gone();
    let run = || run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(run().exit_code(), 1);
    target.come_back();
    let report = run();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(item(&report, CHAT_ITEM).warnings, Vec::<String>::new());
    let (data, _) = target.file(&media(CHAT, "Chat/v.mp4")).unwrap();
    assert!(data == video, "{} bytes", data.len());
    assert!(target.exists(&media(CHAT, PHOTO)));
}

/// phonehop 0.2.0 and older copied no app media and did not say so. Nobody may wipe the old
/// phone because of such a backup.
#[test]
fn a_backup_of_an_older_phonehop_says_that_app_media_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    edit(&backup, "manifest.json", |m| {
        let m = m.as_object_mut().unwrap();
        m.remove("newer_categories").unwrap();
        m["tool_version"] = "0.2.0".into();
    });
    let want = "The phonehop that made this backup could not copy app media (what apps keep in Android/media, such as chat photos): it is not in this backup.";
    let target = FakeDevice::android(34).with_serial("NEW01");
    let mut notices = Vec::new();
    run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    })
    .unwrap();
    notices.retain(|n| !n.contains("to its gallery"));
    assert_eq!(notices, [want]);
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::AppMedia]);
    let err = run_restore(j, &mut |_: &Event| {}).unwrap_err().to_string();
    assert!(err.contains("made by an older phonehop"), "{err}");
}

/// Each item ends once: the phone did not list its apps, but it takes the media.
#[test]
fn app_media_is_reported_once_when_the_phone_does_not_list_its_apps() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&chat_phone(34), tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.fail_next("pm list packages", 1, "Error: no package manager");
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let items = report.items.iter();
    let of_media: Vec<&ItemReport> = items.filter(|i| i.item == CHAT_ITEM).collect();
    assert_eq!(of_media.len(), 1, "{report:?}");
    assert!(is_done(&report, CHAT_ITEM), "{report:?}");
    assert!(!is_done(&report, "apps:com.example.chat"), "{report:?}");
}

/// The backup says so only while it runs. Who checks or restores it later must hear it too.
#[test]
fn a_backup_of_a_phone_that_refused_says_so_later() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    refuses(&d);
    let (backup, _) = backed_up(job(&d, tmp.path()));
    let want = "The phone did not let phonehop read its app media (what apps keep in Android/media, such as chat photos): it is not in this backup.";
    let r = verify(&BackupDir::open(&backup, None).unwrap()).unwrap();
    assert_eq!(r.notes, [want]);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let mut notices = Vec::new();
    run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    })
    .unwrap();
    notices.retain(|n| !n.contains("to its gallery"));
    assert_eq!(notices, [want]);
}

/// `--apps` names nothing that such a job looks at, so an app that is gone is no mistake.
#[test]
fn app_names_do_not_matter_to_a_backup_of_photos() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    let mut j = job(&d, tmp.path());
    j.only = Some(vec![CategoryId::Photos]);
    j.apps = Some(vec!["com.was.removed".into()]);
    assert_eq!(backed_up(j).1.exit_code(), 0);
}

/// An app that came with the phone can only have media here. Whether it has any, this phone
/// does not say: that is no wrong name, and the photos are still copied.
#[test]
fn an_app_of_the_phone_named_on_a_phone_that_refuses_is_no_wrong_name() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    with_gallery(&d);
    refuses(&d);
    let mut j = job(&d, tmp.path());
    j.apps = Some(vec!["com.maker.gallery".into()]);
    let (_, report) = backed_up(j);
    assert!(is_done(&report, "photos:DCIM"), "{report:?}");
    let left_out = &item(&report, "appmedia").outcome;
    assert!(matches!(left_out, Outcome::Skipped { .. }), "{report:?}");
    refuses(&d);
    let mut j = job(&d, tmp.path());
    j.apps = Some(vec!["org.not.there".into()]);
    assert!(run_backup(j, &mut |_: &Event| {}).is_err());
    // The same after an odd error there.
    let path = format!("{R}/Android/media");
    let says = format!("find: {path}: Input/output error");
    d.fail_next(&format!("find {path} -mindepth"), 1, &says);
    let mut j = job(&d, tmp.path());
    j.apps = Some(vec!["com.maker.gallery".into()]);
    let (_, report) = backed_up(j);
    assert!(is_done(&report, "photos:DCIM"), "{report:?}");
    let failed = &item(&report, "appmedia").outcome;
    assert!(matches!(failed, Outcome::Failed { .. }), "{report:?}");
}

#[test]
fn what_the_phone_could_not_show_makes_the_backup_incomplete() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    let path = format!("{R}/Android/media");
    let line = |name: &str| format!("find: {path}/{name}: Permission denied\n");
    let says = line("com.odd") + &line("com.new");
    d.answer_next(
        &format!("find {path} -mindepth"),
        1,
        &format!("{path}/{CHAT}\0"),
        &says,
    );
    let (backup, report) = backed_up(job(&d, tmp.path()));
    assert_eq!(report.exit_code(), 2, "{report:?}");
    assert!(is_done(&report, CHAT_ITEM), "{report:?}");
    let error = &item(&report, "appmedia").outcome;
    assert!(
        matches!(error, Outcome::Failed { error }
            if error.contains("com.odd") && error.contains("com.new") && !error.contains('\n')),
        "{report:?}"
    );
    let dir = BackupDir::open(&backup, None).unwrap();
    assert!(!verify(&dir).unwrap().ok());
}

/// The folder that the phone does not show is of an app that nobody asked for. If it can be of
/// one that was asked for, the backup is still incomplete.
#[test]
fn a_folder_the_phone_cannot_show_is_no_error_for_other_apps() {
    let path = format!("{R}/Android/media");
    let says = format!("find: {path}/com.maker.gallery: Permission denied\n");
    for (apps, code) in [(vec![CHAT], 0), (vec![CHAT, "com.maker.gallery"], 2)] {
        let tmp = tempfile::tempdir().unwrap();
        let d = chat_phone(34);
        let mut gallery = FakeApp::new("com.maker.gallery", 1);
        gallery.system = true;
        d.install_app(gallery);
        d.answer_next(
            &format!("find {path} -mindepth"),
            1,
            &format!("{path}/{CHAT}\0"),
            &says,
        );
        d.find_also_says(&says);
        let mut j = job(&d, tmp.path());
        j.apps = Some(apps.into_iter().map(String::from).collect());
        let (_, report) = backed_up(j);
        assert_eq!(report.exit_code(), code, "{report:?}");
        assert!(is_done(&report, CHAT_ITEM), "{report:?}");
        let failed = report.items.iter().any(|i| i.item == "appmedia");
        assert_eq!(failed, code == 2, "{report:?}");
    }
}

/// Asked for by name: an empty backup with exit code 0 would look as if it was copied.
#[test]
fn only_app_media_on_a_phone_without_any_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let d = source_phone();
    let mut j = job(&d, tmp.path());
    j.only = Some(vec![CategoryId::AppMedia]);
    let (_, report) = backed_up(j);
    let reason = "no app keeps files in Android/media on this phone";
    let skipped = Outcome::Skipped {
        reason: reason.into(),
    };
    assert_eq!(item(&report, "appmedia").outcome, skipped);
}

#[test]
fn a_restore_names_the_apps_without_media_in_the_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    d.install_app(FakeApp::new("org.no.media", 1));
    let backup = backup_of(&d, tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::AppMedia]);
    j.apps = Some(vec![CHAT.into(), "org.no.media".into()]);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(is_done(&report, CHAT_ITEM));
    let none = &item(&report, "appmedia:org.no.media").outcome;
    assert!(
        matches!(none, Outcome::Skipped { reason } if reason.contains("no media in this backup")),
        "{report:?}"
    );
}

/// The user is told to remove that app, and Android then deletes what was restored into it.
#[test]
fn media_of_an_app_with_another_signer_warns_before_the_app_is_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&chat_phone(34), tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let mut other = chat().signed_by("somebody else");
    other.version_code = 1;
    target.install_app(other);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert!(!is_done(&report, "apps:com.example.chat"), "{report:?}");
    assert_eq!(
        item(&report, CHAT_ITEM).warnings,
        [
            "the backup's version of this app was not installed: if you remove the app from the phone, Android deletes these files too, so run the restore again afterwards"
        ]
    );
}

/// The first restore leaves late.jpg empty and stops in the next app's folder. The second one
/// finishes late.jpg. What the app puts there after that is the user's, whatever its date.
#[test]
fn a_broken_file_of_app_media_is_repaired_once_and_then_the_users() {
    let tmp = tempfile::tempdir().unwrap();
    let source = chat_phone(34);
    let photo = format!("{R}/Android/media/{CHAT}/late.jpg");
    source.put_file(&photo, &[7; 20_000], 1_600_000_000);
    let next = format!("{R}/Android/media/org.zzz/z.jpg");
    source.put_file(&next, &[8; 20_000], 1_600_000_000);
    let backup = backup_of(&source, tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.empty_after_restore(&photo);
    target.cut_next_restore_after(usize::MAX);
    target.cut_next_restore_after(8_000);
    target.stay_gone();
    let restore = || {
        let mut j = restore_job(&target, &backup, None);
        j.only = Some(vec![CategoryId::AppMedia]);
        run_restore(j, &mut |_: &Event| {}).unwrap()
    };
    let report = restore();
    assert!(report.stopped.is_some(), "{report:?}");
    target.come_back();
    assert_eq!(target.file(&photo).unwrap().0.len(), 0);
    let report = restore();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    assert_eq!(target.file(&photo).unwrap().0.len(), 20_000);
    target.put_file(&photo, b"the app's own", 1_500_000_000);
    restore();
    let there = target.file(&photo).unwrap();
    assert_eq!(there, (b"the app's own".to_vec(), 1_500_000_000));
}

/// As above, but the first restore runs to its end.
#[test]
fn a_broken_file_is_forgotten_once_repaired_also_after_a_whole_run() {
    let tmp = tempfile::tempdir().unwrap();
    let source = chat_phone(34);
    let photo = media(CHAT, "late.jpg");
    source.put_file(&photo, &[7; 20_000], 1_600_000_000);
    let backup = backup_of(&source, tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    target.empty_after_restore(&photo);
    let restore = || {
        let mut j = restore_job(&target, &backup, None);
        j.only = Some(vec![CategoryId::AppMedia]);
        run_restore(j, &mut |_: &Event| {}).unwrap().exit_code()
    };
    assert_eq!((restore(), restore()), (2, 0));
    assert_eq!(target.file(&photo).unwrap().0.len(), 20_000);
    target.put_file(&photo, b"the app's own", 1_500_000_000);
    restore();
    assert_eq!(target.file(&photo).unwrap().0, b"the app's own");
}

/// Worn-out storage, say. Photos and apps have nothing to do with it.
#[test]
fn an_odd_error_in_android_media_fails_app_media_only() {
    let tmp = tempfile::tempdir().unwrap();
    let d = chat_phone(34);
    let path = format!("{R}/Android/media");
    let breaks = || {
        let says = format!("find: {path}: Input/output error");
        d.fail_next(&format!("find {path} -mindepth"), 1, &says);
    };
    for apps in [None, Some(vec![CHAT.to_string()])] {
        breaks();
        let mut j = job(&d, tmp.path());
        j.apps = apps;
        let (backup, report) = backed_up(j);
        assert_eq!(report.exit_code(), 2, "{report:?}");
        assert!(is_done(&report, "photos:DCIM"), "{report:?}");
        assert!(is_done(&report, "apps:com.example.chat"), "{report:?}");
        let of_media = report.items.iter();
        let of_media: Vec<&ItemReport> = of_media
            .filter(|i| i.category == CategoryId::AppMedia)
            .collect();
        assert_eq!(of_media.len(), 1, "{of_media:?}");
        let outcome = &of_media[0].outcome;
        assert!(
            matches!(outcome, Outcome::Failed { error } if error.contains("Input/output error")),
            "{outcome:?}"
        );
        let dir = BackupDir::open(&backup, None).unwrap();
        assert!(!verify(&dir).unwrap().ok());
    }
    breaks();
    let found = crate::survey::survey(&d).unwrap();
    assert!(found.bytes(CategoryId::Photos).is_some_and(|b| b > 0));
    assert_eq!(found.bytes(CategoryId::AppMedia), None);
}

/// The backup stopped, and said to unlock a phone that was not locked. An Android 9 emulator got
/// the same text right after its first start (2026-12-24), probably for this reason.
#[test]
fn a_phone_without_the_android_folder_backs_up_the_rest() {
    for sdk in [28, 34] {
        let tmp = tempfile::tempdir().unwrap();
        let d = without_android(chat_phone(sdk));
        let mut waited = Vec::new();
        let (backup, report) = run_backup(job(&d, tmp.path()), &mut |e: &Event| {
            if let Event::Waiting { reason } = e {
                waited.push(reason.clone());
            }
        })
        .unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk}: {report:?}");
        assert!(waited.is_empty(), "{sdk}: {waited:?}");
        assert!(is_done(&report, "photos:DCIM"), "{sdk}");
        let of_media = |i: &&ItemReport| i.category == CategoryId::AppMedia;
        assert_eq!(report.items.iter().filter(of_media).count(), 0, "{sdk}");
        let dir = BackupDir::open(&backup, None).unwrap();
        assert!(verify(&dir).unwrap().ok(), "{sdk}");
    }
}

/// The restore makes the folders that it needs.
#[test]
fn app_media_is_restored_to_a_phone_without_the_android_folder() {
    for sdk in [28, 34] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&chat_phone(sdk), tmp.path(), None);
        let target = FakeDevice::android(sdk).with_serial("NEW01");
        target.put_file(&format!("{R}/Music/a.mp3"), b"a", 1);
        let target = without_android(target);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{sdk}: {report:?}");
        assert!(is_done(&report, CHAT_ITEM), "{sdk}: {report:?}");
        let want = Some((b"from a friend".to_vec(), 1_600_000_002));
        assert_eq!(target.file(&media(CHAT, PHOTO)), want, "{sdk}");
    }
}
