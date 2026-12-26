//! Contacts, messages, calls and calendar on the command line.
#![cfg(feature = "fake")]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use support::*;

const DATA: &str = r#"{
  "contacts": [[{"account_type": null, "starred": 0, "groups": [], "data": [{"mimetype": "vnd.android.cursor.item/name", "data1": "Ada", "data2": "Ada"}]}, []],
               [{"account_type": "com.google", "starred": 0, "groups": [], "data": [{"mimetype": "vnd.android.cursor.item/name", "data1": "Cem", "data2": "Cem"}]}, []]],
  "calls": [{"number": "110", "date": 1, "type": 1, "duration": 2}],
  "sms": [{"address": "110", "date": 1, "type": 1, "body": "secret words"}]
}"#;

/// An Android 16 phone whose new contacts go to a Google account.
const GOOGLE: &str = r#"{"google_is_default": true}"#;
const TO_ACCOUNT: &str = "New contacts on this phone go to an account";

fn file(dir: &Path, name: &str, content: &str) -> PathBuf {
    let f = dir.join(name);
    std::fs::write(&f, content).unwrap();
    f
}

/// Runs on a fake phone that has `DATA`.
fn on_phone(c: &mut Command, args: &[&str]) -> Output {
    let (tmp, phone) = (tempfile::tempdir().unwrap(), phone_dir());
    let data = file(tmp.path(), "data.json", DATA);
    let c = fake(c, phone.path()).env("PHONEHOP_FAKE_PHONE_DATA", data);
    within_time(c.args(args))
}

fn backup(dest: &Path) -> PathBuf {
    let to = dest.display().to_string();
    let args = ["backup", "--no-encrypt", "--only", "contacts,calls", "--to"];
    let out = on_phone(&mut bin(), &[&args[..], &[&to]].concat());
    assert!(out.status.success(), "{}", text(&out));
    only_entry(dest)
}

#[test]
fn check_says_how_many_there_are() {
    let out = on_phone(&mut bin(), &["check"]);
    let t = text(&out);
    assert!(t.contains("1 on the phone, 1 more in an account"), "{t}");
    for one in ["1 message\n", "1 call\n", "0 events\n"] {
        assert!(t.contains(one), "{one:?}: {t}");
    }
    let out = on_phone(&mut bin(), &["--json", "check"]);
    let v = json(&out);
    let of = |id: &str| {
        let all = v["categories"].as_array().unwrap();
        all.iter().find(|c| c["category"] == id).unwrap().clone()
    };
    let contacts = of("contacts");
    assert_eq!(contacts["count"], 1);
    assert_eq!(contacts["count_in_accounts"], 1);
    assert!(of("photos").get("count").is_none());
    assert!(!text(&out).contains("secret words"));
}

/// The items have no size before they are read: no "0 B", which looks as if there were nothing.
#[test]
fn a_backup_tells_how_many_and_inspect_shows_them() {
    let dest = tempfile::tempdir().unwrap();
    let to = dest.path().display().to_string();
    let args = ["backup", "--no-encrypt", "--only", "contacts,calls", "--to"];
    let out = on_phone(&mut bin(), &[&args[..], &[&to]].concat());
    let t = text(&out);
    assert!(t.contains("2 contacts, 1 of them of an account"), "{t}");
    assert!(!t.contains("0 B"), "{t}");
    let made = only_entry(dest.path());
    let t = text(&bin().arg("inspect").arg(&made).output().unwrap());
    let line = |c: &str, says: &str| format!("  {c:<10} {says}\n");
    assert!(t.contains(&line("contacts", "2 contacts")), "{t}");
    assert!(t.contains(&line("calls", "1 call")), "{t}");
    assert!(!t.contains("  messages  "), "{t}");
}

/// It uploads people's data, so `--yes` is not enough.
#[test]
fn contacts_go_to_an_account_only_with_their_own_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let made = backup(&tmp.path().join("backups"));
    let google = file(tmp.path(), "google.json", GOOGLE);
    let phone = phone_dir();
    let named = "contacts,calls";
    for (flags, added, code) in [
        (&["--yes"][..], false, 0),
        (&[], false, 0),
        // Asked for by name, and nobody can answer: a script must see that they are missing.
        (&["--only", named], false, 2),
        (&["--yes", "--only", named], false, 2),
        (&["--yes", "--json", "--only", named], false, 2),
        (&["--yes", "--contacts-to-google"], true, 0),
        (&["--contacts-to-google", "--only", named], true, 0),
    ] {
        let mut c = bin();
        let c = fake(&mut c, phone.path())
            .env("PHONEHOP_FAKE_SDK", "36")
            .env("PHONEHOP_FAKE_PHONE_DATA", &google);
        let out = within_time(c.arg("restore").args(flags).arg(&made));
        let t = text(&out);
        assert_eq!(out.status.code(), Some(code), "{flags:?}: {t}");
        assert_eq!(t.contains("1 contact added"), added, "{flags:?}: {t}");
        let says_how = t.contains("--contacts-to-google");
        assert_eq!(says_how, !added, "{flags:?}: {t}");
        assert!(t.contains("1 call added"), "{flags:?}: {t}");
    }
}

/// Somebody at a terminal is asked, once, and only where it makes a difference.
#[test]
fn the_question_about_an_account_is_asked_where_it_matters() {
    let tmp = tempfile::tempdir().unwrap();
    let made = backup(&tmp.path().join("backups"));
    let phone = phone_dir();
    let google = file(tmp.path(), "google.json", GOOGLE);
    let own = file(tmp.path(), "own.json", "{}");
    let by_name = &["--only", "contacts,calls"][..];
    for (data, answers, args, asked, added) in [
        (&google, &["y", "y"][..], &[][..], true, true),
        (&google, &["y", "y"], by_name, true, true),
        // Their own no is no failure, also for contacts asked for by name.
        (&google, &["y", "n"], by_name, true, false),
        (&google, &["y", "n"], &[], true, false),
        // The safe answer is no.
        (&google, &["y", ""], &[], true, false),
        (&google, &["y"], &["--contacts-to-google"], false, true),
        (&google, &["y"], &["--only", "calls"], false, false),
        (&own, &["y"], &[], false, true),
    ] {
        let dump = tmp.path().join("after.json");
        let mut c = answering(answers);
        let c = fake(&mut c, phone.path())
            .env("PHONEHOP_FAKE_SDK", "36")
            .env("PHONEHOP_FAKE_PHONE_DATA", data)
            .env("PHONEHOP_FAKE_DUMP_PHONE_DATA", &dump);
        let out = within_time(c.arg("restore").args(args).arg(&made));
        let t = text(&out);
        assert_eq!(t.contains(TO_ACCOUNT), asked, "{answers:?} {args:?}: {t}");
        assert_eq!(out.status.code(), Some(0), "{answers:?} {args:?}: {t}");
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
        let contacts = after["contacts"].as_array().unwrap().len();
        assert_eq!(contacts, usize::from(added), "{answers:?} {args:?}: {t}");
        assert_eq!(after["calls"].as_array().unwrap().len(), 1);
    }
}

/// The same for a move; `check` of both phones says how many would move.
#[test]
fn a_move_asks_the_same_about_the_new_phone() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let data = file(tmp.path(), "data.json", DATA);
    let google = file(tmp.path(), "google.json", GOOGLE);
    let dump = tmp.path().join("after.json");
    let two = |mut c: Command, args: &[&str]| {
        let c = fake(&mut c, old.path())
            .env("PHONEHOP_FAKE_DEVICE_2", new.path())
            .env("PHONEHOP_FAKE_SDK_2", "36")
            .env("PHONEHOP_FAKE_PHONE_DATA", &data)
            .env("PHONEHOP_FAKE_PHONE_DATA_2", &google)
            .env("PHONEHOP_FAKE_DUMP_PHONE_DATA_2", &dump)
            .args(args);
        within_time(c.args(["--from", "FAKE01", "--to", "FAKE02"]))
    };
    let t = text(&two(bin(), &["check"]));
    assert!(
        t.contains("2 contacts\n") && t.contains("1 message\n"),
        "{t}"
    );
    let v = json(&two(bin(), &["--json", "check"]));
    let cats = v["categories"].as_array().unwrap();
    let calls = cats.iter().find(|c| c["category"] == "calls").unwrap();
    assert_eq!(calls["count"], 1);

    let only = ["transfer", "--only", "contacts,messages"];
    for (answers, flag, added, code) in [
        (&["y", "y"][..], None, 1, 0),
        (&["y", "n"], None, 0, 0),
        // `--yes` leaves the question out, so nobody has answered it.
        (&["y"], Some("--yes"), 0, 2),
        (&["y"], Some("--contacts-to-google"), 1, 0),
    ] {
        let args: Vec<&str> = only.into_iter().chain(flag).collect();
        let out = two(answering(answers), &args);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(code), "{answers:?} {flag:?}: {t}");
        let asked = t.contains("New contacts on the new phone go to an account");
        assert_eq!(asked, flag.is_none(), "{answers:?} {flag:?}: {t}");
        assert!(!t.contains("0 B"), "{t}");
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&dump).unwrap()).unwrap();
        let contacts = after["contacts"].as_array().unwrap().len();
        assert_eq!(contacts, added, "{answers:?} {flag:?}: {t}");
        assert_eq!(after["sms"].as_array().unwrap().len(), 1);
    }
}

/// Before the start, not only when their turn comes.
#[test]
fn the_question_says_that_many_pictures_take_a_while() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    for (pictures, said) in [(5000, false), (5001, true)] {
        let picture =
            serde_json::json!([{ "mms": { "date": 1, "msg_box": 1, "m_type": 132 } }, {}]);
        let data = serde_json::json!({ "mms": vec![picture; pictures] });
        let data = file(tmp.path(), "data.json", &data.to_string());
        let mut c = answering(&["n"]);
        let c = fake(&mut c, old.path())
            .env("PHONEHOP_FAKE_DEVICE_2", new.path())
            .env("PHONEHOP_FAKE_PHONE_DATA", &data)
            .args(["transfer", "--from", "FAKE01", "--to", "FAKE02"]);
        let t = text(&within_time(c));
        let slow = t.contains("About 5001 picture messages: writing them takes about 6 minutes");
        assert_eq!(slow, said, "{t}");
        assert!(t.contains("Cancelled."), "{t}");
    }
}
