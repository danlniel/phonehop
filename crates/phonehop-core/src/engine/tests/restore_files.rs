//! Restores of photos and files.

use std::collections::BTreeMap;
use std::path::Path;

use crate::Error;
use crate::category::shared_storage::{Conflict, new_path};
use crate::device::STORAGE_ROOT as R;
use crate::engine::run_restore;
use crate::fake_phone::FakeDevice;
use crate::format::Manifest;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::Outcome;
use crate::test_support::{backup_of, camera_phone, restore_job, source_phone};

#[test]
fn restore_round_trip_to_a_new_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(35).with_serial("NEW01");
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0);
    let names: Vec<&str> = report.items.iter().map(|i| i.item.as_str()).collect();
    assert_eq!(names, vec!["photos:DCIM", "files:Download", "media-scan"]);
    assert_eq!(
        target.file(&format!("{R}/DCIM/Camera/a.jpg")),
        Some((b"jpeg-a".to_vec(), 1_600_000_000))
    );
    assert_eq!(
        target.file(&format!("{R}/Download/doc.pdf")).unwrap().1,
        1_600_000_001
    );
    assert!(target.log().iter().any(|c| c.starts_with("content call")));
}

#[test]
fn encrypted_restore_needs_the_right_password() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), Some("pw"));
    let target = FakeDevice::android(34);
    assert!(matches!(
        run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}),
        Err(Error::Usage(_))
    ));
    assert!(matches!(
        run_restore(
            restore_job(&target, &backup, Some("bad")),
            &mut |_: &Event| {}
        ),
        Err(Error::WrongPassword)
    ));
    let report = run_restore(
        restore_job(&target, &backup, Some("pw")),
        &mut |_: &Event| {},
    )
    .unwrap();
    assert_eq!(report.exit_code(), 0);
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
}

#[test]
fn only_files_and_full_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::Files]);
    run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(target.exists(&format!("{R}/Download/doc.pdf")));
    assert!(!target.exists(&format!("{R}/DCIM/Camera/a.jpg")));

    let full = FakeDevice::android(34);
    full.set_free_kb(1);
    assert!(matches!(
        run_restore(restore_job(&full, &backup, None), &mut |_: &Event| {}),
        Err(Error::NoSpace { .. })
    ));
}

#[test]
fn a_skipped_link_shows_in_the_restore_report() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    src.put_link(&format!("{R}/DCIM/Camera/latest.jpg"), "a.jpg");
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.items[0].item, "photos:DCIM");
    assert_eq!(report.items[0].warnings.len(), 1, "{report:?}");
    assert!(!target.exists(&format!("{R}/DCIM/Camera/latest.jpg")));
}

#[test]
fn a_nearly_full_phone_still_gets_the_files_it_misses() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("big.mp4", 40_000), ("new.jpg", 3_000)]);
    let backup = backup_of(&src, tmp.path(), None);
    let target = camera_phone(&[("big.mp4", 40_000)]);
    target.set_free_kb(8);
    let mut j = restore_job(&target, &backup, None);
    j.space_reserve = 0;
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let (data, _) = target.file(&format!("{R}/DCIM/Camera/new.jpg")).unwrap();
    assert_eq!(data.len(), 3_000);
}

#[test]
fn running_out_of_space_stops_at_a_file_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("f1.jpg", 6_000), ("f2.jpg", 6_000), ("f3.jpg", 6_000)]);
    src.put_file(&format!("{R}/Download/d.pdf"), b"d", 1);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
    // Each file takes 8 KiB (rounded up to 4 KiB blocks): two fit, the third doesn't.
    target.set_free_kb(20);
    let mut j = restore_job(&target, &backup, None);
    j.space_reserve = 0;
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 1, "{report:?}");
    assert!(report.stopped.is_some());
    for f in ["f1.jpg", "f2.jpg"] {
        let (data, _) = target.file(&format!("{R}/DCIM/Camera/{f}")).unwrap();
        assert_eq!(data.len(), 6_000, "{f}");
    }
    assert!(!target.exists(&format!("{R}/DCIM/Camera/f3.jpg")));
    let photos = &report.items[0];
    assert_eq!(photos.item, "photos:DCIM");
    match &photos.outcome {
        Outcome::Failed { error } => assert!(
            error.contains("2 files restored") && error.contains("1 file not restored"),
            "{error}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(report.items[1].item, "files:Download");
    assert!(matches!(report.items[1].outcome, Outcome::Skipped { .. }));
    assert!(report.items.iter().any(|i| i.item == "media-scan"));
}

#[test]
fn space_used_by_a_failed_series_still_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let src = camera_phone(&[("f.jpg", 6_000)]);
    src.put_file(&format!("{R}/Download/d.pdf"), &[1u8; 6_000], 1);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    target.put_file(&format!("{R}/DCIM/other.jpg"), b"o", 1);
    target.set_free_kb(12);
    // DCIM's tar writes f.jpg (8 KiB), then reports an error: that space is used all the same.
    target.fail_next_restore_exit(1);
    let mut j = restore_job(&target, &backup, None);
    j.space_reserve = 0;
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(target.exists(&format!("{R}/DCIM/Camera/f.jpg")));
    assert!(!target.exists(&format!("{R}/Download/d.pdf")), "{report:?}");
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn a_kept_phone_file_is_named_with_both_sizes() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let files = report
        .items
        .iter()
        .find(|i| i.item == "files:Download")
        .unwrap();
    assert!(
        files.warnings.iter().any(|w| w.contains("Download/doc.pdf")
            && w.contains("4 bytes")
            && w.contains("3000 bytes")),
        "{files:?}"
    );
}

#[test]
fn damaged_part_fails_its_item_only() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let m: Manifest = crate::format::BackupDir::open(&backup, None)
        .unwrap()
        .read_json("manifest.json")
        .unwrap();
    let p = backup.join(&m.parts[0].path);
    let mut b = std::fs::read(&p).unwrap();
    b[10] ^= 1;
    std::fs::write(&p, b).unwrap();
    let target = FakeDevice::android(34);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 2);
    assert!(matches!(report.items[0].outcome, Outcome::Failed { .. }));
    assert!(matches!(report.items[1].outcome, Outcome::Done { .. }));
}

#[test]
fn conflict_policy_is_passed_through() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
    run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(
        target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
        b"mine"
    );
    let mut j = restore_job(&target, &backup, None);
    j.conflict = Conflict::Overwrite;
    run_restore(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(
        target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
        vec![7u8; 3000]
    );
}

/// Android 10 kept the folders `Ä` and `ä` apart; from Android 11 they are one folder. What
/// the second one holds goes into the first, and a name the first one had already is not
/// written over.
#[test]
fn two_top_folders_that_are_one_on_the_new_phone_are_compared_with_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FakeDevice::android(29);
    for (folder, n) in [("Ä", 1u8), ("ä", 2)] {
        src.put_file(&format!("{R}/{folder}/x.txt"), &[n; 3_000], u64::from(n));
        src.put_file(&format!("{R}/{folder}/only{n}.txt"), &[n; 10], 5);
    }
    let backup = backup_of(&src, tmp.path(), None);
    for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
        let target = FakeDevice::android(34);
        let mut j = restore_job(&target, &backup, None);
        j.conflict = conflict;
        let report = run_restore(j, &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        assert!(target.file(&format!("{R}/Ä/x.txt")) == Some((vec![1; 3_000], 1)));
        assert!(target.exists(&format!("{R}/Ä/only1.txt")));
        assert!(target.exists(&format!("{R}/Ä/only2.txt")));
        let second = report.items.iter().find(|i| i.item == "files:ä").unwrap();
        assert!(
            second.warnings.len() == 1 && second.warnings[0].contains("ä/x.txt"),
            "{second:?}"
        );
    }
}

/// The files failed in the backup. Restored weeks later, it says what it does not hold.
#[test]
fn restoring_an_incomplete_backup_says_what_it_lacks() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    // Photos go through; the folder of files cannot be read.
    src.end_next_backup_after(usize::MAX, 0);
    src.end_next_backup_after(0, 1);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    let mut notes = Vec::new();
    let report = run_restore(restore_job(&target, &backup, None), &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notes.push(message.clone());
        }
    })
    .unwrap();
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    let files = report.items.iter().find(|i| i.item == "files:Download");
    match files.map(|i| &i.outcome) {
        Some(Outcome::Skipped { reason }) => {
            assert!(reason.contains("not in this backup"), "{reason}");
        }
        other => panic!("{other:?} {report:?}"),
    }
    assert!(
        notes
            .iter()
            .any(|n| n.contains("incomplete") && n.contains("files:Download")),
        "{notes:?}"
    );
}

/// Such a backup, asked only for what it lacks: the answer says why there is nothing.
#[test]
fn nothing_to_restore_from_an_incomplete_backup_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let src = source_phone();
    // Photos go through; the folder of files cannot be read.
    src.end_next_backup_after(usize::MAX, 0);
    src.end_next_backup_after(0, 1);
    let backup = backup_of(&src, tmp.path(), None);
    let target = FakeDevice::android(34);
    let mut j = restore_job(&target, &backup, None);
    j.only = Some(vec![CategoryId::Files]);
    let err = run_restore(j, &mut |_: &Event| {}).unwrap_err().to_string();
    assert!(
        err.contains("files:Download") && err.contains("not in this backup"),
        "{err}"
    );
}

/// tar on the phone gave up on one file: the photos it wrote are there, and the gallery is
/// told about them.
#[test]
fn photos_of_a_folder_that_failed_still_reach_the_gallery() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&camera_phone(&[("a.jpg", 3_000)]), tmp.path(), None);
    let target = FakeDevice::android(34);
    target.fail_next_restore_exit(1);
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    assert_eq!(report.exit_code(), 2, "{report:?}");
    assert!(target.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    assert!(
        target.log().iter().any(|c| c.starts_with("content call")),
        "{:?}",
        target.log()
    );
}

/// `é` as one character and as `e` with an accent: one file from Android 11 on, two before.
/// The phone's own one is never replaced without a word, whichever of the two has which.
#[test]
fn an_accent_written_in_another_way_is_the_same_file() {
    let spellings = [
        "Caf\u{e9}/r\u{e9}sum\u{e9}.pdf",
        "Cafe\u{301}/re\u{301}sume\u{301}.pdf",
    ];
    for (on_phone, in_backup) in [(0, 1), (1, 0)].map(|(a, b)| (spellings[a], spellings[b])) {
        let [on_phone, in_backup] = [on_phone, in_backup].map(|p| format!("{R}/Download/{p}"));
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(34);
        src.put_file(&in_backup, b"from the backup", 5);
        let backup = backup_of(&src, tmp.path(), None);
        let restored_to = |sdk: u32, data: &[u8], mtime: u64, conflict: Conflict| {
            let target = FakeDevice::android(sdk);
            target.put_file(&on_phone, data, mtime);
            let mut j = restore_job(&target, &backup, None);
            j.conflict = conflict;
            let report = run_restore(j, &mut |_: &Event| {}).unwrap();
            assert_eq!(report.exit_code(), 0, "{report:?}");
            let files = report
                .items
                .into_iter()
                .find(|i| i.item == "files:Download");
            (target, files.unwrap())
        };

        let (target, files) = restored_to(34, b"mine", 9, Conflict::KeepPhone);
        assert_eq!(target.file(&on_phone), Some((b"mine".to_vec(), 9)));
        assert!(!target.exists(&in_backup));
        assert_eq!(files.warnings.len(), 1, "{files:?}");
        assert!(files.warnings[0].contains("sum"), "{files:?}");

        // The same size and date: already there, so not sent.
        let (target, files) = restored_to(34, b"From The Backup", 5, Conflict::KeepPhone);
        assert!(files.warnings.is_empty(), "{files:?}");
        assert_eq!(
            target.file(&on_phone),
            Some((b"From The Backup".to_vec(), 5))
        );

        // Replaced, not added: the folder stays, the file gets the backup's spelling.
        let (target, _) = restored_to(34, b"mine", 9, Conflict::Overwrite);
        let (folder, name) = (on_phone.rsplit_once('/'), in_backup.rsplit_once('/'));
        let replaced = format!("{}/{}", folder.unwrap().0, name.unwrap().1);
        assert_eq!(
            target.file(&replaced),
            Some((b"from the backup".to_vec(), 5))
        );
        assert!(!target.exists(&on_phone) && !target.exists(&in_backup));

        let (target, files) = restored_to(29, b"mine", 9, Conflict::KeepPhone);
        assert!(files.warnings.is_empty(), "{files:?}");
        assert_eq!(target.file(&on_phone), Some((b"mine".to_vec(), 9)));
        assert_eq!(
            target.file(&in_backup),
            Some((b"from the backup".to_vec(), 5))
        );
    }
}

/// Names that differ only in how an accent is written look the same on a screen, so the
/// warning says what differs. In one folder, and in two folders that are one on this phone.
#[test]
fn a_warning_about_two_names_that_look_the_same_says_what_differs() {
    for (one, other, what_differs) in [
        (
            "DCIM/Caf\u{e9}.jpg",
            "DCIM/Cafe\u{301}.jpg",
            ", with its accents written another way",
        ),
        (
            "Caf\u{e9}/x.txt",
            "Cafe\u{301}/x.txt",
            ", with its accents written another way",
        ),
        ("DCIM/Straße.jpg", "DCIM/STRASSE.jpg", ""),
        ("Straße/x.txt", "STRASSE/x.txt", ""),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(29);
        for (name, n) in [(one, 1), (other, 2)] {
            src.put_file(&format!("{R}/{name}"), &[n; 10], u64::from(n));
        }
        let backup = backup_of(&src, tmp.path(), None);
        let target = FakeDevice::android(34);
        let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
        assert_eq!(report.exit_code(), 0, "{report:?}");
        let warnings: Vec<&String> = report.items.iter().flat_map(|i| &i.warnings).collect();
        let expected = [(one, other), (other, one)].map(|(skipped, kept)| {
            format!(
                "skipped {skipped}: for this phone its name is the same as {kept}{what_differs}"
            )
        });
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(expected.contains(warnings[0]), "{warnings:?}");
    }
}

/// `restore --skip-folder`: a folder of the backup is left out, with the reason; a folder
/// the backup does not have is a mistake.
#[test]
fn a_folder_can_be_left_out() {
    let tmp = tempfile::tempdir().unwrap();
    let backup =
        crate::test_support::backup_of(&crate::test_support::source_phone(), tmp.path(), None);
    let target = crate::fake_phone::FakeDevice::android(34).with_serial("NEW01");
    let mut j = crate::test_support::restore_job(&target, &backup, None);
    j.skip_folders = vec!["Download".into()];
    let report = crate::engine::run_restore(j, &mut |_: &crate::model::event::Event| {}).unwrap();
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    let download = report
        .items
        .iter()
        .find(|i| i.item == "files:Download")
        .unwrap();
    assert!(
        matches!(&download.outcome, crate::model::report::Outcome::Skipped { reason } if reason.contains("chose to leave it out")),
        "{download:?}"
    );
    let root = crate::device::STORAGE_ROOT;
    assert!(target.exists(&format!("{root}/DCIM/Camera/a.jpg")));
    assert!(!target.exists(&format!("{root}/Download/doc.pdf")));

    let mut j = crate::test_support::restore_job(&target, &backup, None);
    j.skip_folders = vec!["Music".into()];
    let e = crate::engine::run_restore(j, &mut |_: &crate::model::event::Event| {}).unwrap_err();
    assert!(matches!(e, crate::Error::Usage(_)), "{e:?}");
    assert!(e.to_string().contains("Music"), "{e}");
}

/// A name can hold everything but `/` and a NUL byte: a second restore finds the file again.
#[test]
fn a_file_with_a_line_break_in_its_name_is_sent_once() {
    for name in [
        "a\nb.jpg",
        "a\rb.jpg",
        "a.jpg\r",
        "a.jpg\r\n",
        " a.jpg ",
        // Its second line looks like the line of another file.
        "a\n1 2 /storage/emulated/0/DCIM/b.jpg",
        "a\n@end 0\nb.jpg",
        "sub\r\nfolder /a.jpg",
    ] {
        let phone = FakeDevice::android(29);
        phone.put_file(&format!("{R}/DCIM/{name}"), b"jpeg", 1_600_000_000);
        phone.put_file(&format!("{R}/DCIM/z.jpg"), b"z", 1_600_000_000);
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&phone, tmp.path(), None);
        for sdk in [29, 30, 34] {
            let target = FakeDevice::android(sdk).with_serial("NEW01");
            for says in ["2 files restored", "0 files restored (0.0 MB), 2 already"] {
                let (detail, warnings) = restored(&target, &backup, Conflict::KeepPhone);
                assert!(detail.starts_with(says), "{name:?} on {sdk}: {detail}");
                let changed = sdk >= 30 && name != " a.jpg ";
                assert_eq!(
                    warnings.len(),
                    usize::from(changed),
                    "{name:?}: {warnings:?}"
                );
            }
            let kept = target.file(&format!("{R}/DCIM/{name}")).is_some();
            assert_eq!(kept, sdk < 30 || name == " a.jpg ", "{name:?} on {sdk}");
        }
    }
}

/// What a restore says about the first folder of the backup: how it ended, and its warnings.
fn restored(target: &FakeDevice, backup: &Path, conflict: Conflict) -> (String, Vec<String>) {
    let mut job = restore_job(target, backup, None);
    job.conflict = conflict;
    let report = run_restore(job, &mut |_: &Event| {}).unwrap();
    let mut items = report.items.iter();
    let item = items.find(|i| i.item.starts_with("photos:") || i.item.starts_with("files:"));
    match item.map(|i| (&i.outcome, &i.warnings)) {
        Some((Outcome::Done { detail }, warnings)) => (detail.clone(), warnings.clone()),
        _ => panic!("{report:#?}"),
    }
}

/// Every file in a folder of the phone, by its path below it.
fn files_in(phone: &FakeDevice, folder: &str) -> BTreeMap<String, Vec<u8>> {
    let inside = format!("{R}/{folder}/");
    let all = phone.paths_under(&format!("{R}/{folder}")).into_iter();
    all.filter_map(|path| {
        Some((
            path.strip_prefix(&inside)?.to_string(),
            phone.file(&path)?.0,
        ))
    })
    .collect()
}

/// The names in `DCIM` of an old phone that Android 11 and later refuse, and what they are
/// there. The letters at the end come from the old name.
const CHANGED: [(&str, &str); 4] = [
    ("10:30.jpg", "10_30-########.jpg"),
    ("10?30.jpg", "10_30-########.jpg"),
    ("Trip: Rome/a.jpg", "Trip_ Rome-########/a.jpg"),
    ("Trip: Rome/b*.jpg", "Trip_ Rome-########/b_-########.jpg"),
];

/// An Android 10 phone with those names, a name that they could be taken for, and others.
fn odd_phone() -> FakeDevice {
    let old = FakeDevice::android(29);
    for (i, (name, _)) in CHANGED.iter().enumerate() {
        old.put_file(
            &format!("{R}/DCIM/{name}"),
            name.as_bytes(),
            1_600_000_000 + i as u64,
        );
    }
    for (i, name) in ["10_30.jpg", "Trip_ Rome/a.jpg", "z.jpg "]
        .iter()
        .enumerate()
    {
        old.put_file(
            &format!("{R}/DCIM/{name}"),
            name.as_bytes(),
            1_600_000_100 + i as u64,
        );
    }
    old
}

/// `10_30-########.jpg` is `10_30-3F2A91C0.jpg`.
fn is_like(name: &str, like: &str) -> bool {
    name.len() == like.len()
        && name.chars().zip(like.chars()).all(|(c, l)| match l {
            '#' => c.is_ascii_digit() || ('A'..='F').contains(&c),
            l => c == l,
        })
}

/// Android 11 and later refuse some names. The files arrive under others, each file under one
/// of its own, and the report says which. The next restore finds them.
#[test]
fn a_name_that_the_phone_refuses_is_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let old = odd_phone();
    let backup = backup_of(&old, tmp.path(), None);
    let had = files_in(&old, "DCIM");
    for sdk in [30, 34, 37] {
        let target = FakeDevice::android(sdk).with_serial("NEW01");
        let (detail, warnings) = restored(&target, &backup, Conflict::KeepPhone);
        assert!(detail.starts_with("7 files restored"), "{sdk}: {detail}");
        let has = files_in(&target, "DCIM");
        assert_eq!(has.len(), had.len(), "{sdk}: {has:#?}");
        for (name, data) in &had {
            let like = CHANGED.iter().find(|(old, _)| old == name);
            let like = like.map_or(name.as_str(), |(_, new)| new);
            let found = has
                .iter()
                .find(|(name, d)| is_like(name, like) && *d == data);
            assert!(found.is_some(), "{sdk}: {name} is not there: {has:#?}");
        }
        // The folder once, and each file with such a name of its own.
        assert_eq!(warnings.len(), 4, "{sdk}: {warnings:#?}");
        for (from, to) in [
            ("DCIM/10:30.jpg", "DCIM/10_30-########.jpg"),
            ("DCIM/10?30.jpg", "DCIM/10_30-########.jpg"),
            ("DCIM/Trip: Rome", "DCIM/Trip_ Rome-########"),
            (
                "DCIM/Trip: Rome/b*.jpg",
                "DCIM/Trip_ Rome-########/b_-########.jpg",
            ),
        ] {
            let like = format!("{from} is now {to}: Android 11 and later refuse its old name");
            let said = warnings.iter().filter(|w| is_like(w, &like));
            assert_eq!(said.count(), 1, "{sdk}: {like}: {warnings:#?}");
        }

        let (detail, again) = restored(&target, &backup, Conflict::KeepPhone);
        assert!(
            detail.starts_with("0 files restored (0.0 MB), 7 already"),
            "{sdk}: {detail}"
        );
        assert_eq!(again, warnings, "{sdk}");
        assert_eq!(files_in(&target, "DCIM"), has, "{sdk}");
    }
}

/// Android 9 and 10 take every name.
#[test]
fn a_phone_that_takes_the_name_keeps_it() {
    let tmp = tempfile::tempdir().unwrap();
    let old = odd_phone();
    let backup = backup_of(&old, tmp.path(), None);
    for sdk in [28, 29] {
        let target = FakeDevice::android(sdk).with_serial("NEW01");
        let (_, warnings) = restored(&target, &backup, Conflict::KeepPhone);
        assert_eq!(warnings, Vec::<String>::new(), "{sdk}");
        assert_eq!(files_in(&target, "DCIM"), files_in(&old, "DCIM"), "{sdk}");
    }
}

/// A phone that got Android 11 as an update still has its files with such names. They are the
/// same files, not others.
#[test]
fn an_updated_phone_has_the_old_names_already() {
    let tmp = tempfile::tempdir().unwrap();
    let old = odd_phone();
    let backup = backup_of(&old, tmp.path(), None);
    for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
        let updated = FakeDevice::android(30).with_serial("NEW01");
        for path in old.paths_under(R) {
            if let Some((data, mtime)) = old.file(&path) {
                updated.put_file(&path, &data, mtime);
            }
        }
        let before = updated.paths_under(R);
        let (detail, warnings) = restored(&updated, &backup, conflict);
        assert!(
            detail.starts_with("0 files restored (0.0 MB), 7 already"),
            "{detail}"
        );
        assert_eq!(warnings, Vec::<String>::new());
        assert_eq!(updated.paths_under(R), before, "no empty folder either");
    }
}

/// An updated phone still has a folder under its old name, with some of the files. The others
/// come into a folder with the new name, and the report says why there are two.
#[test]
fn a_folder_that_stays_under_its_old_name_is_told() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(29);
    for name in ["a", "b"] {
        let path = format!("{R}/DCIM/Trip: Rome/{name}.jpg");
        old.put_file(&path, name.as_bytes(), 1_600_000_000);
    }
    let backup = backup_of(&old, tmp.path(), None);
    let updated = FakeDevice::android(30).with_serial("NEW01");
    updated.put_file(&format!("{R}/DCIM/Trip: Rome/a.jpg"), b"a", 1_600_000_000);
    for says in ["1 files restored", "0 files restored (0.0 MB), 2 already"] {
        let (detail, warnings) = restored(&updated, &backup, Conflict::KeepPhone);
        assert!(detail.starts_with(says), "{detail}");
        let like = "DCIM/Trip: Rome is now DCIM/Trip_ Rome-########: Android 11 and later refuse its \
                    old name. The phone's own DCIM/Trip: Rome stays, too";
        assert!(
            matches!(&warnings[..], [w] if is_like(w, like)),
            "{warnings:#?}"
        );
        let has = files_in(&updated, "DCIM");
        assert_eq!(has.len(), 2, "{has:#?}");
        assert!(has.contains_key("Trip: Rome/a.jpg"), "{has:#?}");
    }
}

/// Another version under the old name stays, like any other file of the phone. To replace it,
/// tar would delete it first, and then not be allowed to write the new one: so the backup's
/// comes under the other name, and the report says why there are two.
#[test]
fn another_version_under_the_old_name_is_never_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(29);
    old.put_file(
        &format!("{R}/DCIM/10:30.jpg"),
        b"from the backup",
        1_600_000_000,
    );
    let backup = backup_of(&old, tmp.path(), None);
    let own = format!("{R}/DCIM/10:30.jpg");
    for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
        let updated = FakeDevice::android(30).with_serial("NEW01");
        updated.put_file(&own, b"its own", 1_700_000_000);
        for run in 0..2 {
            let (detail, warnings) = restored(&updated, &backup, conflict);
            assert_eq!(updated.file(&own).unwrap().0, b"its own");
            let has = files_in(&updated, "DCIM");
            let [warning] = &warnings[..] else {
                panic!("{warnings:#?}");
            };
            if conflict == Conflict::KeepPhone {
                assert_eq!(has.len(), 1, "{has:#?}");
                let says =
                    "kept the phone's own DCIM/10:30.jpg (7 bytes; the backup's is 15 bytes)";
                assert_eq!(warning, says);
                continue;
            }
            assert_eq!(has.len(), 2, "{has:#?}");
            assert!(
                has.values().any(|data| data == b"from the backup"),
                "{has:#?}"
            );
            let says = ["1 files restored", "0 files restored (0.0 MB), 1 already"][run];
            assert!(detail.starts_with(says), "{detail}");
            let like = "DCIM/10:30.jpg is now DCIM/10_30-########.jpg: Android 11 and later refuse \
                        its old name. The phone's own DCIM/10:30.jpg stays, too";
            assert!(is_like(warning, like), "{warning}");
        }
        // Both are there now, whatever a later restore is told to do.
        if conflict == Conflict::Overwrite {
            let (detail, _) = restored(&updated, &backup, Conflict::KeepPhone);
            assert!(detail.contains("1 already there, 0 kept"), "{detail}");
        }
    }
}

/// An updated phone can have a file under its old name and, after a restore with `--overwrite`,
/// another one under the new name. A third phone has room for one of them only: the first
/// stays in every run, and the report names both.
#[test]
fn of_two_files_that_get_one_name_the_first_comes_and_the_report_says_so() {
    for (first, second) in [
        ("DCIM/a:b.jpg", new_path("DCIM/a:b.jpg", 34).unwrap()),
        // The one with the new name can come first, too.
        (
            &new_path("DCIM/a|b.jpg", 34).unwrap(),
            "DCIM/a|b.jpg".into(),
        ),
        ("DCIM/T: x/a.jpg", new_path("DCIM/T: x/a.jpg", 34).unwrap()),
    ] {
        let there = new_path(first, 34).unwrap_or(first.to_string());
        let updated = FakeDevice::android(30);
        updated.put_file(&format!("{R}/{first}"), b"first", 1_600_000_000);
        updated.put_file(&format!("{R}/{second}"), b"the second", 1_500_000_000);
        let tmp = tempfile::tempdir().unwrap();
        let backup = backup_of(&updated, tmp.path(), None);
        for conflict in [Conflict::KeepPhone, Conflict::Overwrite] {
            let target = FakeDevice::android(34).with_serial("NEW01");
            for says in ["1 files restored", "0 files restored (0.0 MB), 1 already"] {
                let (detail, warnings) = restored(&target, &backup, conflict);
                assert!(detail.starts_with(says), "{second}: {detail}");
                let why = format!(
                    "skipped {second}: on the phone it would have the same name as {first}, \
                     which the backup has, too"
                );
                assert_eq!(
                    warnings.iter().filter(|w| **w == why).count(),
                    1,
                    "{warnings:#?}"
                );
                let has = target.file(&format!("{R}/{there}")).unwrap();
                assert_eq!(has, (b"first".to_vec(), 1_600_000_000), "{second}");
            }
        }
    }
}

/// The same for two folders at the top of the storage: each is an item of its own.
#[test]
fn of_two_top_folders_that_get_one_name_the_report_says_so() {
    let second = format!("{}/a.txt", new_path("Trip: Rome", 34).unwrap());
    let updated = FakeDevice::android(30);
    updated.put_file(&format!("{R}/Trip: Rome/a.txt"), b"first", 1_600_000_000);
    updated.put_file(&format!("{R}/{second}"), b"the second", 1_500_000_000);
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&updated, tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    let report = run_restore(restore_job(&target, &backup, None), &mut |_: &Event| {}).unwrap();
    let why = format!(
        "skipped {second}: on the phone it would have the same name as Trip: Rome/a.txt, \
         which the backup has, too"
    );
    let all = report.items.iter().flat_map(|item| &item.warnings);
    assert_eq!(all.filter(|w| **w == why).count(), 1, "{report:#?}");
    let has = target.file(&format!("{R}/{second}")).unwrap();
    assert_eq!(has, (b"first".to_vec(), 1_600_000_000));
}

/// Another version under the new name is the phone's own, as for any file.
#[test]
fn a_changed_name_follows_the_rules_for_files_that_differ() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(29);
    old.put_file(
        &format!("{R}/DCIM/10:30.jpg"),
        b"from the backup",
        1_600_000_000,
    );
    let backup = backup_of(&old, tmp.path(), None);
    for (conflict, want) in [
        (Conflict::KeepPhone, &b"edited"[..]),
        (Conflict::Overwrite, b"from the backup"),
    ] {
        let target = FakeDevice::android(34).with_serial("NEW01");
        restored(&target, &backup, conflict);
        let name = files_in(&target, "DCIM").into_keys().next().unwrap();
        target.put_file(&format!("{R}/DCIM/{name}"), b"edited", 1_700_000_000);
        restored(&target, &backup, conflict);
        let has: Vec<_> = files_in(&target, "DCIM").into_iter().collect();
        assert_eq!(has, [(name, want.to_vec())]);
    }
}

/// The folder of a restore can have such a name itself, at the top of the storage.
#[test]
fn a_top_folder_that_the_phone_refuses_is_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(29);
    old.put_file(&format!("{R}/Trip: Rome/sub/a.txt"), b"a", 1_600_000_000);
    old.put_file(&format!("{R}/Trip: Rome/b.txt"), b"b", 1_600_000_001);
    let backup = backup_of(&old, tmp.path(), None);
    let target = FakeDevice::android(34).with_serial("NEW01");
    for says in ["2 files restored", "0 files restored (0.0 MB), 2 already"] {
        let (detail, warnings) = restored(&target, &backup, Conflict::KeepPhone);
        assert!(detail.starts_with(says), "{detail}");
        let like =
            "Trip: Rome is now Trip_ Rome-########: Android 11 and later refuse its old name";
        assert!(
            matches!(&warnings[..], [w] if is_like(w, like)),
            "{warnings:#?}"
        );
        let has = target.paths_under(R);
        let files = has.iter().filter(|path| target.file(path).is_some());
        assert_eq!(files.count(), 2, "{has:#?}");
    }
}
