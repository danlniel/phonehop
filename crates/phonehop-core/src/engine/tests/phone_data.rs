//! Contacts, calls, calendar and messages through whole jobs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use crate::device::Device;
use crate::engine::{
    TransferJob, plan_restore, plan_transfer, run_backup, run_restore, run_transfer,
};
use crate::fake_phone::{FakeDevice, PhoneData};
use crate::format::verify::verify;
use crate::format::{BackupDir, Manifest, Password};
use crate::journal::Journal;
use crate::model::capability::Reason;
use crate::model::category::CategoryId;
use crate::model::event::Event;
use crate::model::report::{Outcome, Report};
use crate::test_support::{job, people_phone, restore_job, source_phone};

const KINDS: [CategoryId; 4] = CategoryId::PHONE_DATA;
const DEX: &str = "/data/local/tmp/phonehop/helper.dex";
const HELPER_GOES: &str = "rm -rf /data/local/tmp/phonehop";

fn detail(r: &Report, item: &str) -> String {
    let found = r.items.iter().find(|i| i.item == item);
    match &found.unwrap_or_else(|| panic!("{item}: {r:?}")).outcome {
        Outcome::Done { detail } => detail.clone(),
        Outcome::Skipped { reason } => format!("skipped: {reason}"),
        Outcome::Failed { error } => format!("FAILED: {error}"),
    }
}

fn warnings(r: &Report, item: &str) -> Vec<String> {
    let found = r.items.iter().find(|i| i.item == item);
    found.map(|i| i.warnings.clone()).unwrap_or_default()
}

fn names(r: &Report) -> Vec<&str> {
    r.items.iter().map(|i| i.item.as_str()).collect()
}

fn pw() -> Option<Password> {
    Some(Password::new("pw"))
}

fn backup(dev: &FakeDevice, dir: &Path) -> (PathBuf, Report) {
    let mut j = job(dev, dir);
    j.only = Some(KINDS.to_vec());
    j.password = pw();
    j.work_factor = Some(10);
    run_backup(j, &mut |_: &Event| {}).unwrap()
}

fn restore(dev: &FakeDevice, backup: &Path) -> (Report, Vec<String>) {
    let mut j = restore_job(dev, backup, Some("pw"));
    j.only = Some(KINDS.to_vec());
    let mut notices = Vec::new();
    let report = run_restore(j, &mut |e: &Event| {
        if let Event::Notice { message } = e {
            notices.push(message.clone());
        }
    });
    (report.unwrap(), notices)
}

fn transfer<'a>(old: &'a FakeDevice, new: &'a FakeDevice, dir: &Path) -> TransferJob<'a> {
    let mut j = TransferJob::new(old, new);
    j.staging = dir.join("staging");
    j.free_space = |_| Ok(u64::MAX);
    j.target.journal = Journal::new(dir.join(".state"));
    j.target.reconnect_timeout = Duration::from_millis(10);
    j.target.only = Some(KINDS.to_vec());
    j
}

/// No file, no permission, no open entry.
fn nothing_left(dev: &FakeDevice, dir: &Path) {
    assert!(!dev.exists(DEX));
    assert!(!dev.exists("/data/local/tmp/phonehop"));
    assert_eq!(dev.phone_data().op("WRITE_SMS"), "ignore");
    let open = Journal::new(dir.join(".state")).pending(&dev.info().serial);
    assert!(open.unwrap().is_empty());
}

/// Android 9 keeps a compiled copy of the helper beside it. That goes, too.
#[test]
fn nothing_of_the_helper_stays_on_android_9() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(28);
    old.set_phone_data(people_phone().phone_data());
    let (_, r) = backup(&old, tmp.path());
    assert_eq!(
        detail(&r, "contacts"),
        "3 contacts, 1 of them of an account"
    );
    nothing_left(&old, tmp.path());
}

/// A Huawei with Android 10 keeps the phone's own contacts under a name of its own. They are not
/// "of an account" that a sign-in brings back.
#[test]
fn the_own_contacts_of_other_makers_come_back() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(29);
    let mut data = people_phone().phone_data();
    data.contacts.truncate(1);
    data.contacts[0].0["account_type"] = json!("com.android.huawei.phone");
    old.set_phone_data(data);
    let (dir, r) = backup(&old, tmp.path());
    assert_eq!(detail(&r, "contacts"), "1 contact");
    let new = FakeDevice::android(34).with_serial("NEW01");
    let (r, _) = restore(&new, &dir);
    assert_eq!(detail(&r, "contacts"), "1 contact added");
}

#[test]
fn the_four_kinds_come_back_and_a_second_restore_adds_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let (dir, r) = backup(&old, tmp.path());
    assert_eq!(
        detail(&r, "contacts"),
        "3 contacts, 1 of them of an account"
    );
    assert_eq!(detail(&r, "calls"), "2 calls");
    assert_eq!(detail(&r, "calendar"), "1 event");
    assert_eq!(detail(&r, "messages"), "4 messages");
    nothing_left(&old, tmp.path());
    let opened = BackupDir::open(&dir, pw()).unwrap();
    let m = opened.manifest().unwrap();
    assert_eq!(m.count(CategoryId::Contacts), Some(3));
    assert_eq!(m.count(CategoryId::Photos), None);
    let text = serde_json::to_string(&m).unwrap() + &serde_json::to_string(&r).unwrap();
    assert!(
        !text.contains("5551234") && !text.contains("Ada") && !text.contains("hello"),
        "no names, no numbers, no words: {text}"
    );
    assert!(verify(&opened).unwrap().ok());

    let new = FakeDevice::android(34).with_serial("NEW01");
    let (r, notices) = restore(&new, &dir);
    assert_eq!(
        detail(&r, "contacts"),
        "2 contacts added; 1 of an account comes back when you sign in to it"
    );
    assert_eq!(detail(&r, "messages"), "4 messages added");
    assert_eq!(names(&r), ["contacts", "calls", "calendar", "messages"]);
    let open_it = |n: &String| n.starts_with("Open your messaging app.");
    assert!(notices.iter().any(open_it), "{notices:?}");
    nothing_left(&new, tmp.path());

    let before = new.phone_data();
    let (r, notices) = restore(&new, &dir);
    assert_eq!(detail(&r, "calls"), "0 calls added, 2 already on the phone");
    assert!(!notices.iter().any(open_it), "{notices:?}");
    let after = new.phone_data();
    assert_eq!(after.sms.len(), before.sms.len());
    assert_eq!(after.mms.len(), before.mms.len());
    assert_eq!(after.contacts.len(), before.contacts.len());
    assert_eq!(after.calendars[0].1.len(), 1);
}

/// They are small, and nobody wants to lose them to a cable that is pulled during the photos.
/// A restore writes them after the files, when nobody needs to look at the phone any more.
#[test]
fn a_backup_starts_with_them() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    dev.set_phone_data(people_phone().phone_data());
    let mut announced = Vec::new();
    let (dir, r) = run_backup(job(&dev, tmp.path()), &mut |e: &Event| {
        if let Event::Started { items, .. } = e {
            announced = items.clone();
        }
    })
    .unwrap();
    let order = [
        "contacts",
        "calls",
        "calendar",
        "messages",
        "photos:DCIM",
        "files:Download",
    ];
    assert_eq!(announced, order);
    let mut ran = names(&r);
    ran.retain(|i| order.contains(i));
    assert_eq!(ran, order);
    // The helper is gone before the photos, which take the longest.
    let log = dev.log();
    let at = |what: &str| log.iter().position(|l| l.starts_with(what)).unwrap();
    assert!(at(HELPER_GOES) < at("tar -c"), "{log:#?}");

    let new = FakeDevice::android(34);
    let r = run_restore(restore_job(&new, &dir, None), &mut |_: &Event| {}).unwrap();
    let mut ran = names(&r);
    ran.retain(|i| order.contains(i));
    assert_eq!(ran[..2], ["photos:DCIM", "files:Download"]);
    assert_eq!(ran[2..], order[..4]);
}

#[test]
fn a_phone_lost_in_the_middle_gets_each_entry_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let new = FakeDevice::android(34);
    new.lose_import_after(1); // the first import, of the contacts
    let (r, _) = restore(&new, &dir);
    assert_eq!(new.phone_data().contacts.len(), 2);
    assert_eq!(new.phone_data().sms.len(), 3);
    assert!(r.stopped.is_none());
    let said = warnings(&r, "contacts");
    assert!(said[0].contains("some of those"), "{said:?}");
    assert_eq!(warnings(&r, "calls"), Vec::<String>::new());
    nothing_left(&new, tmp.path());
}

/// The phone is lost while it writes, and goes on with the entries that have arrived: phonehop
/// waits for that before it looks at what the phone has. Seen on an emulator (2026-12-26): 600
/// contacts became 940.
#[test]
fn what_a_lost_phone_still_writes_does_not_come_twice() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let new = FakeDevice::android(34);
    new.lose_import_after(1);
    new.helper_goes_on(3);
    let mut said = Vec::new();
    let mut j = restore_job(&new, &dir, Some("pw"));
    j.only = Some(KINDS.to_vec());
    // The helper gets at most this long (`helper_limit`): its three looks must fit, also on a
    // busy computer. The fake phone is back at once, so nothing else waits for it.
    j.reconnect_timeout = Duration::from_secs(5);
    let r = run_restore(j, &mut |e: &Event| {
        if let Event::Waiting { reason } = e {
            said.push(reason.clone());
        }
    });
    let r = r.unwrap();
    assert_eq!(new.phone_data().contacts.len(), 2);
    assert_eq!(
        detail(&r, "contacts"),
        "0 contacts added, 2 already on the phone; 1 of an account comes back when you sign in to it"
    );
    assert!(said[1].contains("still writing"), "{said:?}");
    nothing_left(&new, tmp.path());
}

/// The same when phonehop was killed: the next run waits before it takes the permission away,
/// because the phone could not finish a picture message without it.
#[test]
fn the_next_run_waits_for_what_a_killed_one_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let messages = |new: &FakeDevice, limit: Duration, said: &mut Vec<String>| {
        let mut j = restore_job(new, &dir, Some("pw"));
        j.only = Some(vec![CategoryId::Messages]);
        j.reconnect_timeout = limit;
        run_restore(j, &mut |e: &Event| match e {
            Event::Waiting { reason: t } | Event::Notice { message: t } => said.push(t.clone()),
            _ => {}
        })
        .unwrap()
    };
    let killed_run = |looks: u32| {
        let new = FakeDevice::android(34);
        new.lose_import_after(1);
        new.helper_goes_on(looks);
        new.stay_gone();
        let mut j = restore_job(&new, &dir, Some("pw"));
        j.only = Some(vec![CategoryId::Messages]);
        // Nothing reaches the phone any more, so nothing is undone.
        let phone = new.clone();
        let r = run_restore(j, &mut |e: &Event| {
            if let Event::Waiting { .. } = e {
                phone.disconnect_next(u32::MAX);
            }
        });
        assert!(r.unwrap().stopped.is_some());
        assert_eq!(new.phone_data().op("WRITE_SMS"), "allow");
        new.come_back();
        new
    };
    let all = |new: &FakeDevice| (new.phone_data().sms.len(), new.phone_data().mms.len());

    let new = killed_run(3);
    let mut said = Vec::new();
    let r = messages(&new, Duration::from_millis(500), &mut said);
    assert_eq!(
        detail(&r, "messages"),
        "0 messages added, 4 already on the phone"
    );
    assert_eq!(all(&new), (3, 1));
    assert!(said[0].contains("still writing"), "{said:?}");
    nothing_left(&new, tmp.path());

    // One that never ends is stopped, and that is said.
    let new = killed_run(u32::MAX);
    let mut said = Vec::new();
    let r = messages(&new, Duration::from_millis(20), &mut said);
    assert_eq!(
        detail(&r, "messages"),
        "3 messages added, 1 already on the phone"
    );
    assert_eq!(all(&new), (3, 1));
    let stopped = "phonehop stopped that. A picture message may be missing its picture.";
    assert!(said.iter().any(|s| s.ends_with(stopped)), "{said:?}");
    nothing_left(&new, tmp.path());
}

/// The old phone is lost while it is read: each kind is in the backup once.
#[test]
fn a_backup_reads_a_kind_again_when_the_phone_was_lost() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    old.cut_next_export();
    let (dir, r) = backup(&old, tmp.path());
    assert_eq!(r.exit_code(), 0, "{r:?}");
    assert_eq!(
        detail(&r, "contacts"),
        "3 contacts, 1 of them of an account"
    );
    let new = FakeDevice::android(34);
    restore(&new, &dir);
    assert_eq!(new.phone_data().contacts.len(), 2);
}

#[test]
fn a_phone_that_refuses_messages_gets_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let new = FakeDevice::android(34);
    new.refuses_app_ops();
    let (r, _) = restore(&new, &dir);
    let said = detail(&r, "messages");
    assert!(
        said.starts_with("FAILED: This phone doesn't let phonehop write messages"),
        "{said}"
    );
    assert_eq!(detail(&r, "calls"), "2 calls added");
    assert!(r.stopped.is_none());
    nothing_left(&new, tmp.path());
}

/// Android says why it did not take a contact. What it did take is counted.
#[test]
fn entries_that_android_does_not_take_are_counted_and_explained() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let new = FakeDevice::android(34);
    new.sends_contacts_to_google(); // and phonehop does not ask such an old Android
    let (r, _) = restore(&new, &dir);
    assert_eq!(
        detail(&r, "contacts"),
        "FAILED: 2 contacts could not be added (refused; refused); 0 contacts added; 1 of an account comes back when you sign in to it"
    );
    assert_eq!(r.exit_code(), 2);
}

#[test]
fn contacts_go_to_an_account_only_after_a_yes() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let new = FakeDevice::android(36);
    new.sends_contacts_to_google();
    let run = |only: Option<&[CategoryId]>, answer| {
        let mut j = restore_job(&new, &dir, Some("pw"));
        j.only = only.map(<[CategoryId]>::to_vec);
        j.contacts_to_google = answer;
        run_restore(j, &mut |_: &Event| {}).unwrap()
    };
    let by_name = Some(&KINDS[..]);
    for (only, answer, outcome, code) in [
        // Nobody was asked, and they were named: a script must see that they are missing.
        (by_name, None, "FAILED", 2),
        (None, None, "skipped", 0),
        // Somebody said no: that is what they wanted.
        (by_name, Some(false), "skipped", 0),
        (None, Some(false), "skipped", 0),
    ] {
        let r = run(only, answer);
        let said = detail(&r, "contacts");
        let starts = format!("{outcome}: new contacts on this phone go to an account");
        assert!(said.starts_with(&starts), "{only:?} {answer:?}: {said}");
        assert!(said.contains("--contacts-to-google"), "{said}");
        assert_eq!(r.exit_code(), code, "{only:?} {answer:?}");
        assert!(new.phone_data().contacts.is_empty());
        assert_eq!(new.phone_data().calls.len(), 2, "the rest goes on");
    }
    let r = run(Some(&[CategoryId::Contacts]), Some(true));
    assert!(
        detail(&r, "contacts").starts_with("2 contacts added"),
        "{r:?}"
    );
}

#[test]
fn an_old_android_says_what_it_needs_and_gives_the_rest() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(28);
    old.set_phone_data(people_phone().phone_data());
    let (dir, r) = backup(&old, tmp.path());
    assert_eq!(
        detail(&r, "contacts"),
        "3 contacts, 1 of them of an account"
    );
    for item in ["calls", "messages"] {
        // Asked for by name, so a script must see that they are missing.
        let why = Reason::NeedsAndroid12.message();
        assert_eq!(detail(&r, item), format!("FAILED: {why}"));
    }
    let asked = |l: &String| l.contains("sms") || l.contains("mms") || l.contains("call_log");
    assert!(!old.log().iter().any(asked), "{:#?}", old.log());
    let (r, _) = restore(&FakeDevice::android(34), &dir);
    let why = Reason::OldPhoneNeedsAndroid12.message();
    assert_eq!(detail(&r, "calls"), format!("skipped: {why}"));
    // Not asked for by name, they are only left out.
    let r = run_backup(job(&old, tmp.path()), &mut |_: &Event| {});
    assert_eq!(r.unwrap().1.exit_code(), 0);
}

#[test]
fn a_move_brings_them_and_cleans_up_both_phones() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let new = FakeDevice::android(36).with_serial("NEW01");
    let go = || run_transfer(transfer(&old, &new, tmp.path()), &mut |_: &Event| {}).unwrap();
    let r = go();
    assert_eq!(names(&r), ["contacts", "calls", "calendar", "messages"]);
    assert_eq!(detail(&r, "messages"), "4 messages added");
    assert_eq!(
        detail(&go(), "messages"),
        "0 messages added, 4 already on the phone"
    );
    assert_eq!(new.phone_data().mms[0].1[&1], b"jpeg-1");
    for dev in [&old, &new] {
        nothing_left(dev, tmp.path());
    }
    assert_eq!(old.phone_data().sms.len(), 3, "the old phone is only read");
    let set = |l: &String| l.starts_with("appops set");
    assert!(!old.log().iter().any(set), "{:#?}", old.log());
}

/// The plan of a move knows how many there are, and that picture messages need room here.
#[test]
fn a_move_is_planned_with_counts_and_room_for_pictures() {
    let old = people_phone();
    let new = FakeDevice::android(36).with_serial("NEW01");
    let plan = plan_transfer(&old, &new, Some(&KINDS), None, &[]).unwrap();
    let counts: Vec<_> = plan.restore.counts.into_iter().collect();
    assert_eq!(
        counts,
        [
            (CategoryId::Contacts, 3),
            (CategoryId::Messages, 4),
            (CategoryId::Calls, 2),
            (CategoryId::Calendar, 1),
        ]
    );
    let plan = plan_transfer(&old, &new, Some(&KINDS), None, &[]).unwrap();
    assert_eq!(plan.restore.picture_messages, 1);
    assert_eq!(plan.largest_series(), 300 * 1024);
    assert_eq!(plan.bytes(), 0, "an estimate is no size to show");
    let left = |l: &String| l.contains("helper.dex");
    assert!(!old.log().iter().any(left), "a plan leaves nothing there");
}

/// Google Messages lists an RCS group under its own name. Its sent messages list the people,
/// its received ones the owner among them; an ordinary group says who the owner is. On the new
/// phone, all of the group is one conversation of its people.
#[test]
fn a_move_brings_an_rcs_group_as_one_conversation_of_its_people() {
    let (ada, bo, own) = ("+4930555001", "+4930555002", "+4930555999");
    let message = |id: &str, of_box: u64, thread: &[&str], addrs: &[(&str, u64)]| {
        let addrs: Vec<_> = addrs
            .iter()
            .map(|(who, kind)| json!({"address": who, "type": kind, "charset": 106}))
            .collect();
        let line = json!({
            "mms": {"date": 20, "msg_box": of_box, "m_type": 132, "m_id": id},
            "thread": thread, "addrs": addrs,
            "parts": [{"seq": 0, "ct": "text/plain", "text": id}],
        });
        (line, Default::default())
    };
    let group = "abc123@rcs.google.com";
    let old = FakeDevice::android(34);
    old.set_phone_data(PhoneData {
        mms: vec![
            message("r", 1, &[group], &[(ada, 137), (own, 151), (bo, 151)]),
            message(
                "s",
                2,
                &[group],
                &[("insert-address-token", 137), (ada, 151), (bo, 151)],
            ),
            message("g", 1, &[ada, bo], &[(bo, 137), (own, 151), (ada, 151)]),
        ],
        ..PhoneData::default()
    });
    let new = FakeDevice::android(36).with_serial("NEW01");
    let tmp = tempfile::tempdir().unwrap();
    let r = run_transfer(transfer(&old, &new, tmp.path()), &mut |_: &Event| {}).unwrap();
    assert_eq!(detail(&r, "messages"), "3 messages added");
    let threads: Vec<_> = new
        .phone_data()
        .mms
        .iter()
        .map(|(m, _)| m["thread"].clone())
        .collect();
    assert_eq!(threads[..2], [json!([ada, bo]), json!([ada, bo])]);
}

/// phonehop cannot take its file away from a phone that is gone: it says so, and the next run
/// does it.
#[test]
fn what_stays_on_a_lost_phone_is_said_and_taken_away_by_the_next_run() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let mut notices = Vec::new();
    let mut j = job(&old, tmp.path());
    j.only = Some(vec![CategoryId::Contacts]);
    let phone = old.clone();
    let r = run_backup(j, &mut |e: &Event| match e {
        Event::ItemStarted { .. } => phone.disconnect_on(HELPER_GOES, u32::MAX),
        Event::Notice { message } => notices.push(message.clone()),
        _ => {}
    });
    let (_, r) = r.unwrap();
    assert!(detail(&r, "contacts").starts_with("3 contacts"), "{r:?}");
    let said = notices.iter().find(|n| n.contains("still on the phone"));
    let said = said.unwrap_or_else(|| panic!("{notices:?}"));
    assert!(said.contains("the next phonehop run"), "{said}");
    assert!(old.exists(DEX));
    old.disconnect_on("nothing", 0);
    backup(&old, tmp.path());
    nothing_left(&old, tmp.path());
}

/// Thousands of messages take minutes: a stop does not wait for them. The next run goes on.
#[test]
fn a_stop_ends_a_restore_between_two_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, _) = backup(&people_phone(), tmp.path());
    let new = FakeDevice::android(34);
    let mut j = restore_job(&new, &dir, Some("pw"));
    j.only = Some(KINDS.to_vec());
    let stop = j.stop.clone();
    let r = run_restore(j, &mut |e: &Event| match e {
        Event::Counted { item, done: 2, .. } if item == "messages" => stop.stop(),
        _ => {}
    });
    let r = r.unwrap();
    assert_eq!(r.stopped.as_deref(), Some("stopped by you"));
    assert_eq!(detail(&r, "messages"), "FAILED: stopped by you");
    let there = new.phone_data();
    assert_eq!((there.sms.len(), there.mms.len()), (1, 0));
    nothing_left(&new, tmp.path());
    let (r, _) = restore(&new, &dir);
    assert_eq!(
        detail(&r, "messages"),
        "3 messages added, 1 already on the phone"
    );
}

/// In a move the old phone is read first: a stop does not wait for that either.
#[test]
fn a_stop_ends_a_move_while_it_reads_the_old_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let new = FakeDevice::android(34).with_serial("NEW01");
    let j = transfer(&old, &new, tmp.path());
    let stop = j.target.stop.clone();
    let r = run_transfer(j, &mut |e: &Event| match e {
        Event::ItemStarted { item, .. } if item == "contacts" => stop.stop(),
        _ => {}
    });
    let r = r.unwrap();
    assert_eq!(r.stopped.as_deref(), Some("stopped by you"));
    assert!(old.log().iter().any(|l| l.contains("export contacts")));
    let started = |l: &String| l.contains("helper.dex");
    assert!(!new.log().iter().any(started), "{:#?}", new.log());
    for dev in [&old, &new] {
        nothing_left(dev, tmp.path());
    }
}

/// Android takes about 15 picture messages a second, so 5,000 of them are worth a word.
#[test]
fn many_picture_messages_are_said_to_take_a_while() {
    let tmp = tempfile::tempdir().unwrap();
    for (pictures, said) in [(5_000, false), (5_001, true)] {
        let old = people_phone();
        let data = old.phone_data();
        let picture = |n: usize| {
            let mut one = data.mms[0].clone();
            one.0["mms"]["m_id"] = json!(format!("id-{n}"));
            one
        };
        old.set_phone_data(PhoneData {
            mms: (0..pictures).map(picture).collect(),
            ..PhoneData::default()
        });
        let new = FakeDevice::android(34).with_serial("NEW01");
        let mut j = transfer(&old, &new, tmp.path());
        j.target.only = Some(vec![CategoryId::Messages]);
        let mut notices = Vec::new();
        run_transfer(j, &mut |e: &Event| {
            if let Event::Notice { message } = e {
                notices.push(message.clone());
            }
        })
        .unwrap();
        let slow = notices.iter().find(|n| n.contains("picture messages"));
        assert_eq!(slow.is_some(), said, "{pictures}: {notices:?}");
        if let Some(slow) = slow {
            assert!(
                slow.contains("5001") && slow.contains("6 minutes"),
                "{slow}"
            );
        }
    }
}

#[test]
fn counts_are_told_while_they_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mut seen = Vec::new();
    let old = people_phone();
    let mut told = |e: &Event| {
        if let Event::Counted { item, done, total } = e {
            seen.push((item.clone(), *done, *total));
        }
    };
    let mut j = job(&old, tmp.path());
    j.only = Some(vec![CategoryId::Messages]);
    let (dir, _) = run_backup(j, &mut told).unwrap();
    let new = FakeDevice::android(34);
    run_restore(restore_job(&new, &dir, None), &mut told).unwrap();
    let last = ("messages".to_string(), 4, 4);
    assert_eq!(seen.len(), 8, "{seen:?}");
    assert_eq!((&seen[3], &seen[7]), (&last, &last));
}

/// A move reads them from the old phone first. Nobody may take that for a standstill.
#[test]
fn a_move_tells_the_counts_while_it_reads_and_while_it_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (people_phone(), FakeDevice::android(34).with_serial("NEW01"));
    let mut j = transfer(&old, &new, tmp.path());
    j.target.only = Some(vec![CategoryId::Messages]);
    let mut seen = Vec::new();
    run_transfer(j, &mut |e: &Event| {
        if let Event::Counted { item, done, total } = e {
            assert_eq!(item, "messages");
            seen.push((*done, *total));
        }
    })
    .unwrap();
    let once = [(1, 4), (2, 4), (3, 4), (4, 4)];
    assert_eq!(seen, [once, once].concat());
}

/// The phone is lost for the last time, and is back at once: its helper still writes. The job
/// may not take the note away by which the next run knows that it has to wait.
#[test]
fn after_the_last_lost_try_the_helper_is_waited_for_too() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let mut data = old.phone_data();
    let one = data.contacts[0].clone();
    let named = |n: usize| {
        let mut c = one.clone();
        c.0["data"][0]["data1"] = json!(format!("C{n}"));
        c
    };
    data.contacts = (0..6).map(named).collect();
    old.set_phone_data(data);
    let (dir, _) = backup(&old, tmp.path());
    let new = FakeDevice::android(34).with_serial("NEW01");
    let only_contacts = || {
        let mut j = restore_job(&new, &dir, Some("pw"));
        j.only = Some(vec![CategoryId::Contacts]);
        j.reconnect_timeout = Duration::from_millis(20);
        j
    };
    new.lose_import_after(1);
    let (mut losses, mut waited) = (1, 0);
    let r = run_restore(only_contacts(), &mut |e: &Event| match e {
        Event::Notice { message } if message.contains("goes on with try") => {
            losses += 1;
            new.lose_import_after(1);
            if losses == 4 {
                new.helper_goes_on(u32::MAX);
            }
        }
        Event::Waiting { reason } if reason.contains("still writing") => waited += 1,
        _ => {}
    })
    .unwrap();
    assert!(r.stopped.is_some());
    assert_eq!(waited, 1);
    run_restore(only_contacts(), &mut |_: &Event| {}).unwrap();
    assert_eq!(new.phone_data().contacts.len(), 6, "each once");
    nothing_left(&new, tmp.path());
}

/// A SIM alone is no call and no message.
#[test]
fn a_phone_with_a_sim_and_nothing_else_has_no_part() {
    let tmp = tempfile::tempdir().unwrap();
    let old = FakeDevice::android(34);
    old.set_phone_data(PhoneData {
        sims: vec![json!({"_id": 1, "icc_id": "8900000000000000001", "sim_id": 0})],
        ..PhoneData::default()
    });
    let (dir, _) = backup(&old, tmp.path());
    let m = BackupDir::open(&dir, pw()).unwrap().manifest().unwrap();
    assert_eq!(m.count(CategoryId::Calls), Some(0));
    assert!(m.parts.is_empty(), "{:?}", m.parts);
}

/// A text to a group is a picture message for Android, and takes as long to write.
#[test]
fn a_backup_says_how_many_picture_messages_it_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let old = people_phone();
    let mut data = old.phone_data();
    let group = |n: usize| {
        let line = json!({
            "mms": {"date": 20 + n, "msg_box": 1, "m_type": 132, "m_id": format!("group-{n}")},
            "thread": ["+491705551234", "+491705551235"],
            "addrs": [{"address": "+491705551234", "type": 137, "charset": 106}],
            "parts": [{"seq": 0, "ct": "text/plain", "text": "hi all"}],
        });
        (line, Default::default())
    };
    data.mms.extend((0..5_000).map(group));
    old.set_phone_data(data);
    let (dir, _) = backup(&old, tmp.path());
    let mut m = BackupDir::open(&dir, pw()).unwrap().manifest().unwrap();
    let new = FakeDevice::android(34).with_serial("NEW01");
    let plan = |m: &Manifest| plan_restore(new.info(), m, true, None, None).unwrap();
    assert_eq!(plan(&m).picture_messages, 5_001);
    assert!(plan(&m).slow_messages().unwrap().contains("6 minutes"));
    // A backup that does not say it: most have one file.
    m.categories
        .iter_mut()
        .for_each(|c| c.picture_messages = None);
    assert_eq!(plan(&m).picture_messages, 2_501);
}

/// Everything else moves. The messages come with the next run, when there is room.
#[test]
fn too_little_room_on_the_computer_for_the_messages_keeps_only_them_back() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (people_phone(), FakeDevice::android(34).with_serial("NEW01"));
    let mut j = transfer(&old, &new, tmp.path());
    j.free_space = |_| Ok(1024);
    let r = run_transfer(j, &mut |_: &Event| {}).unwrap();
    let said = detail(&r, "messages");
    assert!(said.starts_with("FAILED: this computer needs "), "{said}");
    assert_eq!(detail(&r, "calls"), "2 calls added");
    assert_eq!((r.exit_code(), new.phone_data().sms.len()), (2, 0));
    let mut j = transfer(&old, &new, tmp.path());
    j.free_space = |_| Ok(1024);
    j.target.only = Some(vec![CategoryId::Messages]);
    let e = run_transfer(j, &mut |_: &Event| {})
        .unwrap_err()
        .to_string();
    assert!(
        e.starts_with("Nothing to move. messages: this computer needs"),
        "{e}"
    );
}

/// An empty phone is an empty phone, and no failure.
#[test]
fn a_phone_without_any_has_none() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, r) = backup(&FakeDevice::android(34), tmp.path());
    assert_eq!(detail(&r, "contacts"), "0 contacts");
    assert_eq!(r.exit_code(), 0);
    let m = BackupDir::open(&dir, pw()).unwrap().manifest().unwrap();
    assert_eq!(m.count(CategoryId::Messages), Some(0));
    let new = people_phone();
    let mut j = restore_job(&new, &dir, Some("pw"));
    j.only = Some(KINDS.to_vec());
    let e = run_restore(j, &mut |_: &Event| {}).unwrap_err();
    assert!(e.to_string().starts_with("Nothing to restore"), "{e}");
}
