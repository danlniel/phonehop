//! Contacts: every account's in a backup, only the phone's own in a restore (spec §9).

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::helper::Helper;
use crate::category::phone_data::text_files::{TextFiles, each_file, read_text};
use crate::category::phone_data::vcard::{self, Contact, ITEM};
use crate::category::phone_data::{Copied, Count, Restored, keys, text};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::PartSeriesWriter;
use crate::model::category::CategoryId;

/// What makers call the phone's own account. Android itself has no name for it.
const OWN_ACCOUNTS: [&str; 2] = ["vnd.sec.contact.phone", "com.android.contacts.default"];

/// Which contacts are the phone's own, and which are an app's copies of them.
struct Accounts {
    own: Vec<String>,
    copies: Vec<String>,
}

impl Accounts {
    /// From the first line of the helper.
    fn of(line: Option<Value>) -> Accounts {
        let about = line.map(|l| l["about"].clone()).unwrap_or_default();
        let mut own: Vec<String> = OWN_ACCOUNTS.map(str::to_string).to_vec();
        own.extend(about["local_type"].as_str().map(str::to_string));
        let copies = about["copies"].as_array().cloned().unwrap_or_default();
        let copies = copies.iter().filter_map(Value::as_str).map(str::to_string);
        Accounts {
            copies: copies.filter(|c| !own.contains(c)).collect(),
            own,
        }
    }

    /// None: an app's copy, such as WhatsApp's. The app makes it again.
    fn contact(&self, line: &Value, photo: Vec<u8>) -> Option<Contact> {
        let account = line["account_type"].as_str().map(str::to_string);
        if account.as_ref().is_some_and(|a| self.copies.contains(a)) {
            return None;
        }
        let account = account.filter(|a| !self.own.contains(a));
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

/// What people know a contact by: its name, and its numbers and addresses. Without any of
/// them: everything that is written in it.
fn known_by(c: &Contact) -> (String, HashSet<String>) {
    let of = |kind: &str| {
        let kind = format!("{ITEM}{kind}");
        let rows = c.rows.iter().filter(move |r| text(r, "mimetype") == kind);
        rows.map(|r| text(r, "data1"))
    };
    let name = keys::words(&of("name").next().unwrap_or_default());
    let mut reach: HashSet<String> = of("phone_v2").map(|n| keys::number(&n)).collect();
    reach.extend(of("email_v2").map(|a| keys::words(&a)));
    if name.is_empty() && reach.is_empty() {
        reach.extend(c.rows.iter().map(|r| keys::words(&text(r, "data1"))));
    }
    reach.remove(""); // an empty column is nothing in common
    (name, reach)
}

/// The contacts of the phone, by name.
#[derive(Default)]
struct OnPhone(HashMap<String, Vec<HashSet<String>>>);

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
        let same = |other: &HashSet<String>| {
            !other.is_disjoint(&reach) || (other.is_empty() && reach.is_empty())
        };
        self.0.get(&name).is_some_and(|all| all.iter().any(same))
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
        each_file(series, |_, file| {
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
    Ok(r.answered(sent, answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::vcard::tests::row;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::format::PartInfo;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::journal::Journal;
    use crate::test_support::part_spec;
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
        let journal = Journal::new(dir.join("state"));
        let mut w = PartSeriesWriter::new(part_spec(dir, "contacts", CategoryId::Contacts));
        let copied = backup(&Helper::new(dev, &journal), &mut w, &mut |_| {}).unwrap();
        (copied, w.finish().unwrap())
    }

    fn put_back(dev: &FakeDevice, dir: &Path, parts: &[PartInfo], google: bool) -> Restored {
        let journal = Journal::new(dir.join("state"));
        let series = SeriesReader::new(dir, parts, None);
        restore(&Helper::new(dev, &journal), &series, google, &mut |_| {}).unwrap()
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
