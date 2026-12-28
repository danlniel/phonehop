//! A move shares its steps with a backup (reading the old phone into a temporary folder) and
//! with a restore (writing the new phone). What those steps say names the move and the phone,
//! not a backup or a restore (spec §8.3).

use std::path::Path;
use std::time::Duration;

use crate::device::STORAGE_ROOT as R;
use crate::engine::{TransferJob, run_transfer, wait_for_phones};
use crate::fake_phone::FakeDevice;
use crate::journal::Journal;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{ItemReport, Outcome, Report};
use crate::test_support::{CHAT, app_phone, camera_phone, people_phone, rooted_target};

fn transfer<'a>(old: &'a FakeDevice, new: &'a FakeDevice, dir: &Path) -> TransferJob<'a> {
    let mut j = TransferJob::new(old, new);
    j.staging = dir.join("staging");
    j.free_space = |_| Ok(u64::MAX);
    let t = &mut j.target;
    t.journal = Journal::new(dir.join(".state"));
    t.reconnect_timeout = Duration::from_millis(10);
    t.framework_timeout = Duration::from_secs(1);
    t.framework_settle = Duration::ZERO;
    t.wifi_save_timeout = Duration::from_secs(1);
    j
}

/// The report, and what was said while the phones were waited for.
fn run(j: TransferJob<'_>) -> (Report, Vec<String>) {
    let mut waits = Vec::new();
    let report = run_transfer(j, &mut |e: &Event| {
        if let Event::Waiting { reason } = e {
            waits.push(reason.clone());
        }
    })
    .unwrap();
    (report, waits)
}

fn item<'r>(report: &'r Report, name: &str) -> &'r ItemReport {
    let found = report.items.iter().find(|i| i.item == name);
    found.unwrap_or_else(|| panic!("{name} in {report:#?}"))
}

/// The old phone's app data passes through a temporary folder: a name that is no text is
/// stored changed, and the warning says what the move does with it.
#[test]
fn a_name_that_is_no_text_is_said_for_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let old = app_phone().with_serial("OLD01");
    let bad = format!("/data/data/{CHAT}/files/bad");
    old.put_file(&bad, b"1", 1);
    old.name_is_no_text(&bad, b"b\xe4d");
    let new = rooted_target();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Apps, CategoryId::AppData]);
    j.target.confirm_app_data = Some(true);
    let (report, _) = run(j);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    let data = item(&report, &format!("appdata:{CHAT}"));
    assert_eq!(
        data.warnings,
        [
            "ce/files/b\\xe4d: its name is not valid text, so the move writes it as ce/files/b\u{fffd}d"
        ]
    );
}

/// The new phone asks about an install (Play Protect): the wait names it.
#[test]
fn an_install_the_new_phone_does_not_finish_names_the_new_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let old = app_phone().with_serial("OLD01");
    let new = FakeDevice::android(35).with_serial("NEW01");
    new.install_commits_take(Duration::from_millis(500));
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Apps]);
    j.target.install_notice_after = Duration::from_millis(5);
    let (report, waits) = run(j);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    let want = format!(
        "Waiting for the new phone: {CHAT} is not installed yet; if the new phone asks about it (Play Protect), answer there"
    );
    assert_eq!(waits, [want]);
}

/// A restarted old phone that is still locked: the wait says which phone to unlock.
#[test]
fn a_locked_phone_is_named_while_it_is_waited_for() {
    for (old_is_locked, phone) in [(true, "old phone"), (false, "new phone")] {
        let old = camera_phone(&[("a.jpg", 10)]).with_serial("OLD01");
        let new = FakeDevice::android(35).with_serial("NEW01");
        let locked = if old_is_locked { &old } else { &new };
        locked.unlocks_itself_after(2);
        let mut waits = Vec::new();
        wait_for_phones(
            &old,
            &new,
            None,
            Duration::from_secs(5),
            &mut |e: &Event| {
                if let Event::Waiting { reason } = e {
                    waits.push(reason.clone());
                }
            },
        )
        .unwrap();
        let want = format!("The {phone} was restarted and is locked. Unlock it");
        assert!(
            waits.len() == 1 && waits[0].starts_with(&want),
            "{waits:#?}"
        );
    }
}

/// The new phone was lost while it wrote contacts, and its helper goes on with what it got:
/// the wait for it names the new phone.
#[test]
fn a_helper_that_still_writes_is_named_by_its_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (people_phone(), FakeDevice::android(34).with_serial("NEW01"));
    new.lose_import_after(1);
    new.helper_goes_on(3);
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Contacts]);
    // The helper gets at most this long (`helper_limit`): its three looks must fit, also on a
    // busy computer. The fake phone is back at once, so nothing else waits for it.
    j.target.reconnect_timeout = Duration::from_secs(5);
    let (report, waits) = run(j);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    let writing = waits.iter().filter(|w| w.contains("still writing"));
    let writing: Vec<&String> = writing.collect();
    assert_eq!(
        writing,
        ["The new phone is still writing what phonehop sent before. Waiting up to a minute."]
    );
}

/// New contacts on the new phone go to an account: they are left out, and the reason says
/// how to move them.
#[test]
fn contacts_left_for_an_account_say_how_to_move_them() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let new = FakeDevice::android(36).with_serial("NEW01");
    new.sends_contacts_to_google();
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Contacts]);
    j.target.contacts_to_google = Some(false);
    let (report, _) = run(j);
    match &item(&report, "contacts").outcome {
        Outcome::Skipped { reason } => {
            assert!(
                reason.starts_with("new contacts on the new phone go to an account"),
                "{reason}"
            );
            assert!(reason.ends_with("then move the contacts again"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}

/// The gallery step after the photos says what it did with the moved files.
#[test]
fn the_gallery_step_speaks_of_the_moved_files() {
    let tmp = tempfile::tempdir().unwrap();
    let old = camera_phone(&[("a.jpg", 1_000)]).with_serial("OLD01");
    let new = FakeDevice::android(34).with_serial("NEW01");
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let (report, _) = run(j);
    assert_eq!(report.exit_code(), 0, "{report:#?}");
    assert!(new.exists(&format!("{R}/DCIM/Camera/a.jpg")));
    let want = "gallery and file apps will show the moved files";
    assert_eq!(
        item(&report, "media-scan").outcome,
        Outcome::Done {
            detail: want.into()
        }
    );
}

/// An app of the new phone changes a file right after it was moved (review of 0.4.1, m2).
#[test]
fn a_moved_file_an_app_changed_is_said_for_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let old = camera_phone(&[("a.jpg", 1_000)]).with_serial("OLD01");
    let new = FakeDevice::android(34).with_serial("NEW01");
    new.grow_after_restore(&format!("{R}/DCIM/Camera/a.jpg"));
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let (report, _) = run(j);
    let want = "DCIM/Camera/a.jpg has already changed on the new phone since it was moved";
    assert_eq!(item(&report, "photos:DCIM").warnings, [want], "{report:#?}");
}

/// A link in a folder of the old phone is left out, and the warning says so for the move.
#[test]
fn a_link_of_the_old_phone_is_said_for_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let old = camera_phone(&[("a.jpg", 1_000)]).with_serial("OLD01");
    old.put_link(&format!("{R}/DCIM/Camera/l"), "a.jpg");
    let new = FakeDevice::android(34).with_serial("NEW01");
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Photos]);
    let (report, _) = run(j);
    let want = "skipped DCIM/Camera/l: Symlink entries are not moved";
    assert_eq!(item(&report, "photos:DCIM").warnings, [want], "{report:#?}");
}
