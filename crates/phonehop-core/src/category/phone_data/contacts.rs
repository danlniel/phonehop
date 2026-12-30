//! Contacts: every account's in a backup, only the phone's own in a restore.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::helper::Helper;
use crate::category::phone_data::text_files::{TextFiles, each_file, is_ours, read_text};
use crate::category::phone_data::vcard::{self, Contact, ITEM};
use crate::category::phone_data::{Copied, Count, Restored, keys, text};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::PartSeriesWriter;
use crate::model::category::CategoryId;

/// What makers call the phone's own account and those of its SIMs, from public lists. Android
/// itself has no name for them. `check` goes by these names alone; the helper also asks the phone.
/// An account that people sign in to must not be here, such as `com.xiaomi` for Xiaomi's cloud:
/// its contacts would come back twice.
pub(super) const OWN_ACCOUNTS: [&str; 18] = [
    "vnd.sec.contact.phone",
    "com.android.contacts.default",
    "com.android.huawei.phone",
    "com.android.hihonor.phone",
    "com.oppo.contacts.device",
    "com.android.localphone",
    "Local Phone Account",
    "com.sonyericsson.localcontacts",
    "com.htc.android.pcsc",
    "com.lge.phone",
    "vnd.sec.contact.sim",
    "vnd.sec.contact.sim2",
    "com.android.huawei.sim",
    "com.android.huawei.secondsim",
    "com.android.sim",
    "SIM Account",
    "USIM Account",
    "UIM Account",
];

/// Accounts of a cloud, also when the phone does not name them. Its list can be empty for a moment
/// after the first start, and their contacts would then come twice: from the backup, and at sign-in.
const CLOUDS: [&str; 2] = ["com.google", "com.xiaomi"];

/// Which contacts signing in to an account brings back, and which are an app's copies.
struct Accounts {
    /// Something on the phone syncs the contacts of these. No other account's come back.
    synced: Vec<String>,
    copies: Vec<String>,
}

impl Accounts {
    /// From the first line of the helper.
    fn of(line: Option<Value>) -> Accounts {
        let about = line.map(|l| l["about"].clone()).unwrap_or_default();
        let mut own: Vec<String> = OWN_ACCOUNTS.map(str::to_string).to_vec();
        own.extend(about["local_type"].as_str().map(str::to_string));
        let names = |list: &str| -> Vec<String> {
            let names = about[list].as_array().into_iter().flatten();
            let names = names.filter_map(Value::as_str).map(str::to_string);
            names.filter(|n| !own.contains(n)).collect()
        };
        let mut synced = names("synced");
        synced.extend(
            CLOUDS
                .map(str::to_string)
                .into_iter()
                .filter(|c| !own.contains(c)),
        );
        Accounts {
            copies: names("copies"),
            synced,
        }
    }

    /// None: an app's copy, such as WhatsApp's. The app makes it again.
    fn contact(&self, line: &Value, photo: Vec<u8>) -> Option<Contact> {
        let account = line["account_type"].as_str().map(str::to_string);
        if account.as_ref().is_some_and(|a| self.copies.contains(a)) {
            return None;
        }
        let account = account.filter(|a| self.synced.contains(a));
        Some(Contact::from_phone(line, photo, account))
    }
}

fn each_on_phone(
    helper: &Helper,
    photos: bool,
    mut each: impl FnMut(Contact) -> Result<()>,
) -> Result<()> {
    helper.export(CategoryId::Contacts, photos, |lines| {
        let accounts = Accounts::of(lines.line()?);
        while let Some(line) = lines.line()? {
            let photo = match line["bytes"].as_u64() {
                Some(n) => lines.bytes(n)?,
                None => Vec::new(),
            };
            if let Some(contact) = accounts.contact(&line, photo) {
                each(contact)?;
            }
        }
        Ok(())
    })
}

pub fn backup(helper: &Helper, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let mut files = TextFiles::new("contacts", "vcf");
    let mut copied = Copied::default();
    each_on_phone(helper, true, |contact| {
        files.push(w, &vcard::write(&contact))?;
        copied.count += 1;
        copied.in_accounts += u64::from(contact.account.is_some());
        count(copied.count);
        Ok(())
    })?;
    files.finish(w)?;
    Ok(copied)
}

/// How people reach a contact. Without a name, a number or an address: everything that is
/// written in it.
#[derive(Default)]
struct Reach {
    /// By `keys::number`, so that only a few are compared.
    numbers: HashMap<String, Vec<String>>,
    words: HashSet<String>,
}

impl Reach {
    fn is_empty(&self) -> bool {
        self.numbers.is_empty() && self.words.is_empty()
    }

    /// Whether both have a number or an address in common, or neither has one.
    fn meets(&self, other: &Reach) -> bool {
        let alike = |(end, of_self): (&String, &Vec<String>)| {
            let of_other = other.numbers.get(end).into_iter().flatten();
            let mut pairs = of_other.flat_map(|b| of_self.iter().map(move |a| (a, b)));
            pairs.any(|(a, b)| keys::same_number(a, b))
        };
        (self.is_empty() && other.is_empty())
            || !self.words.is_disjoint(&other.words)
            || self.numbers.iter().any(alike)
    }
}

/// What people know a contact by: its name, and how they reach it.
fn known_by(c: &Contact) -> (String, Reach) {
    let of = |kind: &str| {
        let kind = format!("{ITEM}{kind}");
        let rows = c.rows.iter().filter(move |r| text(r, "mimetype") == kind);
        rows.map(|r| text(r, "data1"))
    };
    let name = keys::words(&of("name").next().unwrap_or_default());
    let mut reach = Reach::default();
    for number in of("phone_v2") {
        let same_end = reach.numbers.entry(keys::number(&number)).or_default();
        same_end.push(number);
    }
    reach.words.extend(of("email_v2").map(|a| keys::words(&a)));
    if name.is_empty() && reach.is_empty() {
        let all = c.rows.iter().map(|r| keys::words(&text(r, "data1")));
        reach.words.extend(all);
    }
    // An empty column is nothing in common.
    reach.numbers.remove("");
    reach.words.remove("");
    (name, reach)
}

/// The contacts of the phone, by name.
#[derive(Default)]
struct OnPhone(HashMap<String, Vec<Reach>>);

impl OnPhone {
    fn read(helper: &Helper) -> Result<OnPhone> {
        let mut there = OnPhone::default();
        each_on_phone(helper, false, |contact| {
            let (name, reach) = known_by(&contact);
            there.0.entry(name).or_default().push(reach);
            Ok(())
        })?;
        Ok(there)
    }

    fn has(&self, contact: &Contact) -> bool {
        let (name, reach) = known_by(contact);
        let mut same_name = self.0.get(&name).into_iter().flatten();
        same_name.any(|other| other.meets(&reach))
    }
}

/// `to_google`: the user agreed to put them into the account that is the default for new
/// contacts (Android 16+).
pub fn restore(
    helper: &Helper,
    series: &SeriesReader,
    to_google: bool,
    count: &mut Count,
) -> Result<Restored> {
    let there = OnPhone::read(helper)?;
    let mut r = Restored::default();
    let (mut seen, mut sent) = (0, 0);
    let answer = helper.import(CategoryId::Contacts, |send| {
        send(
            &json!({"account": if to_google { "default" } else { "phone" }}),
            &[],
        )?;
        each_file(series, |name, file| {
            if !is_ours(name, "contacts", "vcf") {
                return Ok(());
            }
            for contact in vcard::read(&read_text(file)?)? {
                seen += 1;
                count(seen);
                if contact.account.is_some() {
                    r.in_accounts += 1;
                } else if there.has(&contact) {
                    r.already += 1;
                } else {
                    let mut line = json!({
                        "starred": i32::from(contact.starred),
                        "groups": contact.groups,
                        "data": contact.rows,
                    });
                    if !contact.photo.is_empty() {
                        line["bytes"] = contact.photo.len().into();
                    }
                    send(&line, &contact.photo)?;
                    sent += 1;
                }
            }
            Ok(())
        })
    })?;
    match answer.without_photo {
        0 => {}
        1 => r.notes.push("1 contact was added without its photo: Android could not read it, or it is too large".into()),
        n => r.notes.push(format!("{n} contacts were added without their photos: Android could not read them, or they are too large")),
    }
    Ok(r.answered(sent, answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::tests;
    use crate::category::phone_data::vcard::tests::row;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::format::PartInfo;
    use serde_json::json;
    use std::path::Path;

    fn line(name: &str, number: &str, account: Value) -> (Value, Vec<u8>) {
        let rows = [
            row("name", json!({"data1": name, "data2": name})),
            row("phone_v2", json!({"data1": number, "data2": 2})),
        ];
        (
            json!({"account_type": account, "starred": 0, "groups": [], "data": rows}),
            Vec::new(),
        )
    }

    fn phone(contacts: Vec<(Value, Vec<u8>)>) -> FakeDevice {
        let dev = FakeDevice::android(34);
        dev.set_phone_data(PhoneData {
            contacts,
            ..PhoneData::default()
        });
        dev
    }

    fn back_up(dev: &FakeDevice, dir: &Path) -> (Copied, Vec<PartInfo>) {
        tests::back_up(dev, dir, CategoryId::Contacts, |h, w| {
            backup(h, w, &mut |_| {})
        })
    }

    fn put_back(dev: &FakeDevice, dir: &Path, parts: &[PartInfo], google: bool) -> Restored {
        tests::put_back(dev, dir, parts, |h, s| restore(h, s, google, &mut |_| {})).unwrap()
    }

    #[test]
    fn the_phones_own_come_back_once_and_an_accounts_are_left_to_it() {
        let tmp = tempfile::tempdir().unwrap();
        let old = phone(vec![
            line("Ada", "+49 170 5551234", Value::Null),
            line("Ada", "+49 170 5551234", Value::Null), // the user has it twice
            line("Bob", "0171 5559999", json!("vnd.sec.contact.phone")),
            line("Cem", "112", json!("com.google")),
            line("Ada", "+49 170 5551234", json!("com.whatsapp")), // the app's own copy
        ]);
        let (copied, parts) = back_up(&old, tmp.path());
        assert_eq!((copied.count, copied.in_accounts), (4, 1));

        let new = phone(vec![line("bob", "+49 171 555 9999", json!("com.google"))]);
        let r = put_back(&new, tmp.path(), &parts, false);
        assert_eq!((r.added, r.already, r.in_accounts, r.failed), (2, 1, 1, 0));
        let r = put_back(&new, tmp.path(), &parts, false);
        assert_eq!(
            (r.added, r.already, r.in_accounts),
            (0, 3, 1),
            "nothing twice"
        );
        assert_eq!(new.phone_data().contacts.len(), 3);
    }

    /// A maker's name for the phone's own account, or a SIM: signing in does not bring them back.
    #[test]
    fn contacts_that_no_sign_in_brings_back_are_the_phones_own() {
        for (sdk, account) in [
            (29, "com.android.huawei.phone"),
            (29, "com.android.huawei.sim"),
            (29, "vnd.sec.contact.sim"),
            (29, "a.maker.nobody.knows"),
            (34, "a.maker.nobody.knows"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let old = FakeDevice::android(sdk);
            old.set_phone_data(PhoneData {
                contacts: vec![line("Ada", "110", json!(account))],
                ..PhoneData::default()
            });
            let (copied, parts) = back_up(&old, tmp.path());
            assert_eq!((copied.count, copied.in_accounts), (1, 0), "{account}");
            let new = phone(Vec::new());
            let r = put_back(&new, tmp.path(), &parts, false);
            assert_eq!((r.added, r.in_accounts), (1, 0), "{account}");
            let there = &new.phone_data().contacts[0].0;
            assert!(there["account_type"].is_null(), "a contact of the phone");
        }
    }

    /// The name that Android gives counts, even if an app syncs contacts under it.
    #[test]
    fn the_account_that_android_calls_the_phones_own_is_that() {
        for (sdk, in_accounts) in [(30, 0), (29, 1)] {
            let tmp = tempfile::tempdir().unwrap();
            let old = FakeDevice::android(sdk);
            old.set_phone_data(PhoneData {
                contacts: vec![line("Ada", "110", json!("com.google"))],
                ..PhoneData::default()
            });
            old.calls_its_own_account("com.google");
            let (copied, _) = back_up(&old, tmp.path());
            assert_eq!(copied.in_accounts, in_accounts, "Android {sdk}");
        }
    }

    /// `com.xiaomi` is the account that people sign in to, for Xiaomi's cloud. The phone's own
    /// contacts have another name there.
    #[test]
    fn contacts_of_xiaomis_cloud_are_left_for_the_account() {
        let tmp = tempfile::tempdir().unwrap();
        let old = phone(vec![
            line("Ada", "110", json!("com.xiaomi")),
            line("Bob", "112", json!("com.android.contacts.default")),
        ]);
        let (copied, parts) = back_up(&old, tmp.path());
        assert_eq!((copied.count, copied.in_accounts), (2, 1));
        let r = put_back(&phone(Vec::new()), tmp.path(), &parts, false);
        assert_eq!((r.added, r.in_accounts), (1, 1));
    }

    /// Right after its first start, a phone can say that nothing syncs contacts.
    #[test]
    fn contacts_of_the_big_clouds_are_of_an_account_whatever_the_phone_says() {
        let tmp = tempfile::tempdir().unwrap();
        let old = phone(vec![
            line("Ada", "110", json!("com.google")),
            line("Bob", "112", json!("com.xiaomi")),
            line("Cem", "115", Value::Null),
            line("Dana", "116", json!("com.android.huawei.phone")),
        ]);
        old.syncs_no_contacts();
        let (copied, parts) = back_up(&old, tmp.path());
        assert_eq!((copied.count, copied.in_accounts), (4, 2));
        let r = put_back(&phone(Vec::new()), tmp.path(), &parts, false);
        assert_eq!((r.added, r.in_accounts), (2, 2));
    }

    /// The SIM has come along to the new phone, or an account has synced: nothing comes twice.
    #[test]
    fn a_contact_of_any_account_is_already_there() {
        let tmp = tempfile::tempdir().unwrap();
        let sim = "com.android.huawei.sim";
        let (_, parts) = back_up(&phone(vec![line("Ada", "110", json!(sim))]), tmp.path());
        for account in [sim, "vnd.sec.contact.sim", "com.google"] {
            let new = phone(vec![line("Ada", "110", json!(account))]);
            let r = put_back(&new, tmp.path(), &parts, false);
            assert_eq!((r.added, r.already), (0, 1), "{account}");
        }
    }

    #[test]
    fn a_contact_without_a_number_is_found_by_its_name() {
        let tmp = tempfile::tempdir().unwrap();
        let named = |n: &str| {
            let rows = [row("name", json!({"data1": n, "data2": n}))];
            (
                json!({"account_type": null, "starred": 0, "groups": [], "data": rows}),
                Vec::new(),
            )
        };
        let note = |n: &str| {
            let rows = [row("note", json!({"data1": n}))];
            (
                json!({"account_type": null, "starred": 0, "groups": [], "data": rows}),
                Vec::new(),
            )
        };
        let (_, parts) = back_up(&phone(vec![named("Ada"), note("a"), note("b")]), tmp.path());
        let new = phone(vec![line("Ada", "110", Value::Null), note("a")]);
        let r = put_back(&new, tmp.path(), &parts, false);
        assert_eq!(
            (r.added, r.already),
            (2, 1),
            "Ada has no number here, and one there"
        );
        assert_eq!(put_back(&new, tmp.path(), &parts, false).added, 0);
    }

    /// One company, one name, two cities: only the area code tells them apart. Another spelling
    /// of the number is still the same number.
    #[test]
    fn a_number_with_another_area_code_is_another_contact() {
        for (backup, there, same) in [
            ("+49 89 5551234", "+49 30 5551234", false),
            ("089 5551234", "030/5551234", false),
            ("+62 21 5551234", "0812 5551234", false),
            ("+62 812 5551234", "0812 5551234", true),
            ("5551234", "+49 30 5551234", true),
            ("+49 (0)30 5551234", "+49 30 5551234", true),
            ("8 912 345-67-89", "+7 912 345 67 89", true),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let (_, parts) = back_up(
                &phone(vec![line("Office", backup, Value::Null)]),
                tmp.path(),
            );
            let new = phone(vec![line("Office", there, Value::Null)]);
            let r = put_back(&new, tmp.path(), &parts, false);
            assert_eq!(r.already == 1, same, "{backup} {there}");
            let r = put_back(&new, tmp.path(), &parts, false);
            assert_eq!((r.added, r.already), (0, 1), "{backup}: nothing twice");
        }
    }

    /// An empty number is not a number in common.
    #[test]
    fn nothing_in_common_is_not_the_same_contact() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(&phone(vec![line("Ada", "", Value::Null)]), tmp.path());
        let mut other = line("Ada", "", Value::Null);
        let email = row("email_v2", json!({"data1": "ada@example.com", "data2": 1}));
        other.0["data"]
            .as_array_mut()
            .unwrap()
            .push(Value::Object(email));
        let new = phone(vec![other]);
        assert_eq!(put_back(&new, tmp.path(), &parts, false).added, 1);
    }

    /// Android takes at most 1 MB at once, and the helper makes a larger photo smaller. If that
    /// fails, the contact comes without it, and the report says so.
    #[test]
    fn a_contact_with_a_very_large_photo_comes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let with = |name: &str, photo: &[u8]| {
            let mut large = photo.to_vec();
            large.resize(1_500_000, 7);
            (line(name, "110", Value::Null).0, large)
        };
        let old = phone(vec![
            with("Ada", b"\xff\xd8 a jpeg"),
            with("Bob", b"broken"),
        ]);
        let (_, parts) = back_up(&old, tmp.path());
        let new = phone(Vec::new());
        let r = put_back(&new, tmp.path(), &parts, false);
        assert_eq!((r.added, r.failed), (2, 0));
        assert_eq!(
            r.notes,
            [
                "1 contact was added without its photo: Android could not read it, or it is too large"
            ]
        );
        let photos: Vec<bool> = (new.phone_data().contacts.iter())
            .map(|(_, photo)| !photo.is_empty())
            .collect();
        assert_eq!(photos, [true, false]);
        assert_eq!(put_back(&new, tmp.path(), &parts, false).already, 2);
    }

    #[test]
    fn with_google_as_the_default_only_a_yes_brings_them_in() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(&phone(vec![line("Ada", "110", Value::Null)]), tmp.path());
        let new = phone(Vec::new());
        new.sends_contacts_to_google();
        assert_eq!(put_back(&new, tmp.path(), &parts, false).failed, 1);
        assert_eq!(put_back(&new, tmp.path(), &parts, true).added, 1);
        assert_eq!(new.phone_data().contacts[0].0["account_type"], "com.google");
    }
}
