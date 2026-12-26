//! How many contacts, calls, events and messages a phone has, without the helper: `check`, a
//! preview and a plan leave nothing on a phone.

use crate::category::phone_data::calendar::LOCAL;
use crate::category::phone_data::contacts::OWN_ACCOUNTS;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::model::category::CategoryId;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counted {
    /// The phone's own.
    pub own: u64,
    /// Those of an account, such as Google's. An app's own copies are among them.
    pub in_accounts: u64,
}

pub(crate) const CONTACTS: &str = "content://com.android.contacts/raw_contacts";
pub(crate) const EVENTS: &str = "content://com.android.calendar/events";
pub(crate) const CALLS: &str = "content://call_log/calls";
pub(crate) const SMS: &str = "content://sms";
pub(crate) const MMS: &str = "content://mms";

/// How `content` prints a contact without an account.
const NO_ACCOUNT: &str = "NULL";

// Only what a backup copies.
const RECEIVED_OR_SENT: &str = "type IN (1,2)";
const PICTURES: &str = "msg_box IN (1,2) AND m_type!=130";
/// Without voicemail.
const REAL_CALLS: &str = "type!=4";
/// Without the cancelled dates of a repeated event: they belong to it.
const REAL_EVENTS: &str =
    "deleted=0 AND (original_id IS NULL OR eventStatus IS NULL OR eventStatus!=2)";

/// The question for new contacts, and its answer: `ACCOUNT_STATE_CLOUD`.
pub(crate) const DEFAULT_ACCOUNT: &str = "queryDefaultAccountForNewContacts";
const STATE: &str = "key_default_account_state=";
const TO_AN_ACCOUNT: &str = "3";

/// What the phone said, whole. Without its last line, the phone was lost.
fn ask(dev: &dyn Device, args: &[&str]) -> Result<String> {
    let cmd = Cmd::new("content").args(args.iter().copied()).end_marked();
    let answer = dev.run(&cmd)?.end_mark();
    let (text, _) = answer.ok_or_else(|| Error::DeviceGone(dev.info().serial.clone()))?;
    Ok(text)
}

/// One column of every row; None when the phone did not give a list.
fn column(dev: &dyn Device, uri: &str, name: &str, only: &str) -> Result<Option<Vec<String>>> {
    let query = ["query", "--uri", uri, "--projection", name, "--where", only];
    Ok(rows(&ask(dev, &query)?, name))
}

fn rows(answer: &str, name: &str) -> Option<Vec<String>> {
    let sign = format!(" {name}=");
    let rows: Vec<String> = answer
        .lines()
        .filter(|l| l.starts_with("Row: "))
        .filter_map(|l| l.split_once(&sign).map(|(_, v)| v.trim().to_string()))
        .collect();
    let none = answer.contains("No result found.");
    (none || !rows.is_empty()).then_some(rows)
}

/// None: the phone did not say.
fn pictures(dev: &dyn Device) -> Result<Option<u64>> {
    let all = column(dev, MMS, "_id", PICTURES)?;
    Ok(all.map(|a| a.len() as u64))
}

pub fn picture_messages(dev: &dyn Device) -> Result<u64> {
    Ok(pictures(dev)?.unwrap_or(0))
}

/// None: the phone did not say.
pub fn count(dev: &dyn Device, kind: CategoryId) -> Result<Option<Counted>> {
    let of_accounts = |rows: Vec<String>| {
        let is_own = |a: &str| a == NO_ACCOUNT || a == LOCAL || OWN_ACCOUNTS.contains(&a);
        let own = rows.iter().filter(|a| is_own(a)).count() as u64;
        Counted {
            own,
            in_accounts: rows.len() as u64 - own,
        }
    };
    let all_own = |own: u64| Counted {
        own,
        in_accounts: 0,
    };
    Ok(match kind {
        CategoryId::Contacts => {
            column(dev, CONTACTS, "account_type", "deleted=0")?.map(of_accounts)
        }
        CategoryId::Calendar => column(dev, EVENTS, "account_type", REAL_EVENTS)?.map(of_accounts),
        CategoryId::Calls => {
            column(dev, CALLS, "_id", REAL_CALLS)?.map(|a| all_own(a.len() as u64))
        }
        CategoryId::Messages => {
            let sms = column(dev, SMS, "_id", RECEIVED_OR_SENT)?;
            let both = sms.zip(pictures(dev)?);
            both.map(|(sms, mms)| all_own(sms.len() as u64 + mms))
        }
        _ => None,
    })
}

/// Android 16 and later can send every new contact to an account, and then refuse one for the
/// phone alone. It is what the user chose in the Contacts app, or the maker's default.
pub fn contacts_go_to_an_account(dev: &dyn Device) -> Result<bool> {
    if dev.info().sdk < 36 {
        return Ok(false);
    }
    let call = [
        "call",
        "--uri",
        "content://com.android.contacts",
        "--method",
    ];
    let answer = ask(dev, &[&call[..], &[DEFAULT_ACCOUNT]].concat())?;
    Ok(state_of(&answer) == Some(TO_AN_ACCOUNT))
}

/// The number in `Result: Bundle[{key_default_account_state=1}]`.
fn state_of(answer: &str) -> Option<&str> {
    let (_, after) = answer.split_once(STATE)?;
    after.split(|c: char| !c.is_ascii_digit()).next()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::test_support::{helper_fixture, people_phone};

    #[test]
    fn rows_are_counted_without_the_helper() {
        let dev = FakeDevice::android(34);
        for kind in CategoryId::PHONE_DATA {
            let none = Some(Counted::default());
            assert_eq!(count(&dev, kind).unwrap(), none, "{kind:?}");
        }
        let dev = people_phone();
        let c = |kind| count(&dev, kind).unwrap().unwrap();
        let of = |own, in_accounts| Counted { own, in_accounts };
        assert_eq!(c(CategoryId::Contacts), of(2, 1));
        assert_eq!(c(CategoryId::Calls), of(2, 0));
        assert_eq!(c(CategoryId::Calendar), of(1, 0));
        assert_eq!(c(CategoryId::Messages), of(4, 0));
        assert_eq!(picture_messages(&dev).unwrap(), 1);
        assert!(!dev.log().iter().any(|l| l.contains("helper.dex")));
        assert_eq!(count(&dev, CategoryId::Photos).unwrap(), None);
    }

    /// A phone that shows adb's shell drafts, unsent messages and cancelled dates counts what
    /// a backup copies of them.
    #[test]
    fn only_what_a_backup_copies_is_counted() {
        let dev = FakeDevice::android(34);
        dev.shows_all_messages();
        let mms = |of_box: u32, kind: u32| {
            let line = json!({"mms": {"msg_box": of_box, "m_type": kind}, "parts": []});
            (line, Default::default())
        };
        let mut data = dev.phone_data();
        data.sms = [1, 2, 3, 5, 6].map(|t| json!({ "type": t })).to_vec();
        data.mms = vec![mms(1, 132), mms(2, 128), mms(3, 128), mms(1, 130)];
        let event = |id: u32, of: u32| json!({"_id": id, "original_id": of, "eventStatus": 1});
        let mut cancelled = event(3, 1);
        cancelled["eventStatus"] = json!(2);
        let called_off = json!({"_id": 4, "eventStatus": 2});
        let events = vec![json!({"_id": 1}), event(2, 1), cancelled, called_off];
        data.calendars = vec![(json!({"account_type": "com.google"}), events)];
        dev.set_phone_data(data);
        let own = count(&dev, CategoryId::Messages).unwrap().unwrap().own;
        assert_eq!((own, picture_messages(&dev).unwrap()), (4, 2));
        let events = count(&dev, CategoryId::Calendar).unwrap().unwrap();
        assert_eq!((events.own, events.in_accounts), (0, 3));
    }

    /// What Android 17 prints.
    #[test]
    fn the_answers_of_a_real_android_are_read() {
        let rows_of = |file: &str, name: &str| rows(&helper_fixture(file), name).unwrap();
        for (file, n) in [
            ("content-query-calls.txt", 40),
            ("content-query-sms.txt", 40),
            ("content-query-mms.txt", 10),
            ("content-query-none.txt", 0),
        ] {
            assert_eq!(rows_of(file, "_id").len(), n, "{file}");
        }
        let accounts = |file: &str| rows_of(file, "account_type");
        assert_eq!(accounts("content-query-raw-contacts.txt"), ["NULL"; 40]);
        assert_eq!(accounts("content-query-events.txt"), ["LOCAL"; 40]);
        for (file, state) in [("local", "2"), ("not-set", "1")] {
            let answer = helper_fixture(&format!("content-call-default-account-{file}.txt"));
            assert_eq!(state_of(&answer), Some(state));
        }
        // Not seen on an emulator, which has no account: the state beside the account's name.
        let cloud = "Result: Bundle[{account_name=a, key_default_account_state=3, account_type=b}]";
        assert_eq!(state_of(cloud), Some(TO_AN_ACCOUNT));
        let other = "Result: Bundle[{key_default_account_state=30}]";
        assert_ne!(state_of(other), Some(TO_AN_ACCOUNT));
    }

    #[test]
    fn an_answer_that_is_no_list_is_no_zero() {
        let dev = people_phone();
        let says = "Error while accessing provider:contacts\njava.lang.SecurityException: no\n";
        for (kind, uri) in [
            (CategoryId::Contacts, CONTACTS),
            (CategoryId::Messages, SMS),
            (CategoryId::Messages, MMS),
        ] {
            dev.answer_next(&format!("content query --uri {uri} "), 0, "", says);
            assert_eq!(count(&dev, kind).unwrap(), None, "{uri}");
        }
        dev.cut_next_answer_to("content query", 0, 0);
        let lost = count(&dev, CategoryId::Contacts);
        assert!(matches!(lost, Err(Error::DeviceGone(_))), "{lost:?}");
        let dev = FakeDevice::android(36);
        dev.cut_next_answer_to("content call", 0, 0);
        let lost = contacts_go_to_an_account(&dev);
        assert!(matches!(lost, Err(Error::DeviceGone(_))), "{lost:?}");
    }

    /// The names that makers give the phone's own account.
    #[test]
    fn a_makers_own_account_is_the_phones() {
        let dev = FakeDevice::android(34);
        let contact = |account: &str| (json!({ "account_type": account }), Vec::new());
        dev.set_phone_data(PhoneData {
            contacts: OWN_ACCOUNTS
                .iter()
                .chain(&["com.whatsapp", "com.google"])
                .map(|a| contact(a))
                .collect(),
            ..PhoneData::default()
        });
        let found = count(&dev, CategoryId::Contacts).unwrap().unwrap();
        assert_eq!(
            (found.own, found.in_accounts),
            (OWN_ACCOUNTS.len() as u64, 2)
        );
        for name in [
            "com.android.huawei.phone",
            "com.oppo.contacts.device",
            "com.xiaomi",
        ] {
            assert!(OWN_ACCOUNTS.contains(&name), "{name}");
        }
    }

    #[test]
    fn only_android_16_can_send_contacts_to_an_account() {
        let dev = |sdk| {
            let d = FakeDevice::android(sdk);
            d.sends_contacts_to_google();
            d
        };
        assert!(contacts_go_to_an_account(&dev(36)).unwrap());
        assert!(!contacts_go_to_an_account(&dev(34)).unwrap());
        assert!(!contacts_go_to_an_account(&FakeDevice::android(36)).unwrap());
    }
}
