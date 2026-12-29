//! Whose a contact or a calendar of an iPhone is. Android cannot sync iCloud, so iCloud's are
//! copied to the phone itself. Those of Google and Exchange come back when people sign in.

use std::collections::{BTreeSet, HashMap};

use crate::iphone::{HOME, IphoneBackup};
use crate::{Error, Result};

const ACCOUNTS: &str = "Library/Accounts/Accounts3.sqlite";
/// Android's type for Google's accounts.
const GOOGLE: &str = "com.google";
/// Any name but a phone's own: no Android phone has one type for all of these.
const EXCHANGE: &str = "exchange";

/// How an iPhone gets the entries of a list. The numbers are the same for contacts and
/// calendars.
const KIND_LOCAL: i64 = 0;
const KIND_EXCHANGE: i64 = 1;

/// The accounts whose lists nothing on Android brings back: the iPhone's own, and iCloud. The end
/// of what the iPhone calls their types.
const OF_THE_IPHONE: [&str; 4] = [
    ".appleaccount",
    ".appleid",
    ".appleidauthentication",
    ".onmydevice",
];

/// Whose a list of contacts or a calendar is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Whose {
    /// The iPhone's own, or iCloud's: it goes to the phone itself.
    Phone,
    /// Of an account that Android has, too, with Android's type for it: signing in brings it back.
    Account(String),
    /// Of a server that Android can have an account for, but not by itself: it goes to the phone,
    /// and would come a second time with that account.
    OtherServer,
    /// Of a server, and nothing says of which: treated like the one before.
    Unknown,
}

/// What the iPhone calls the type of each account, by its identifier.
#[derive(Default)]
pub struct Accounts {
    types: HashMap<String, String>,
    /// The backup has them, but they are damaged or of a layout that phonehop does not know.
    pub unreadable: bool,
}

impl Accounts {
    /// Without that database, or with a damaged one, only the names of the lists are left to go
    /// by.
    pub fn read(b: &IphoneBackup) -> Result<Accounts> {
        match Accounts::types(b) {
            Ok(types) => Ok(Accounts {
                types,
                unreadable: false,
            }),
            Err(e @ Error::Stopped) => Err(e),
            Err(_) => Ok(Accounts {
                types: HashMap::new(),
                unreadable: true,
            }),
        }
    }

    fn types(b: &IphoneBackup) -> Result<HashMap<String, String>> {
        let Some(d) = b.database("the accounts", HOME, ACCOUNTS)? else {
            return Ok(HashMap::new());
        };
        let mut types = HashMap::new();
        d.each("ZACCOUNTTYPE", &["ZIDENTIFIER"], |r| {
            types.insert(r.id, r.text("ZIDENTIFIER"));
            Ok(())
        })?;
        let mut all: HashMap<i64, (String, Option<i64>, Option<i64>)> = HashMap::new();
        let wanted = ["ZIDENTIFIER", "ZACCOUNTTYPE", "ZPARENTACCOUNT"];
        d.each_of_main("ZACCOUNT", &wanted, |r| {
            let row = (
                r.text("ZIDENTIFIER"),
                r.int("ZACCOUNTTYPE"),
                r.int("ZPARENTACCOUNT"),
            );
            all.insert(r.id, row);
            Ok(())
        })?;
        // Contacts and calendars belong to an account inside the one that people sign in to.
        let top = |mut id: i64| {
            for _ in 0..8 {
                match all.get(&id).and_then(|(_, _, parent)| *parent) {
                    Some(parent) if all.contains_key(&parent) => id = parent,
                    _ => break,
                }
            }
            let kind = all.get(&id).and_then(|(_, kind, _)| *kind);
            kind.and_then(|k| types.get(&k))
        };
        let mut found = HashMap::new();
        for (id, (name, ..)) in &all {
            if let (false, Some(kind)) = (name.is_empty(), top(*id)) {
                found.insert(name.clone(), d.shared(kind)?);
            }
        }
        Ok(found)
    }

    /// `kind`, `name`: what the list says itself. When nothing says whose it is, it is copied:
    /// twice is better than never.
    pub fn whose(&self, kind: i64, identifiers: &[&str], name: &str) -> Whose {
        if kind == KIND_EXCHANGE {
            return Whose::Account(EXCHANGE.into());
        }
        let name = name.to_lowercase();
        let says_google = |text: &str| text.contains("google") || text.contains("gmail");
        let known = identifiers.iter().find_map(|id| self.types.get(*id));
        match known.map(|t| t.to_lowercase()) {
            Some(t) if says_google(&t) => Whose::Account(GOOGLE.into()),
            Some(t) if OF_THE_IPHONE.iter().any(|own| t.ends_with(own)) => Whose::Phone,
            Some(_) => Whose::OtherServer,
            None if says_google(&name) => Whose::Account(GOOGLE.into()),
            None if kind == KIND_LOCAL || name.contains("icloud") => Whose::Phone,
            None => Whose::Unknown,
        }
    }
}

/// The lists of servers that went to the phone itself, for people to read.
#[derive(Default)]
pub struct Told {
    unreadable: bool,
    others: BTreeSet<String>,
    unknown: BTreeSet<String>,
}

impl Told {
    pub fn new(accounts: &Accounts) -> Told {
        Told {
            unreadable: accounts.unreadable,
            ..Told::default()
        }
    }

    /// Something of this list went to the phone.
    pub fn add(&mut self, whose: &Whose, name: &str) {
        match whose {
            Whose::OtherServer => self.others.insert(name.into()),
            Whose::Unknown => self.unknown.insert(name.into()),
            Whose::Phone | Whose::Account(_) => false,
        };
    }

    /// `what`: "the contacts".
    pub fn notes(self, what: &str) -> Vec<String> {
        let mut notes = Vec::new();
        if self.unreadable {
            notes.push(format!("the accounts of this iPhone backup could not be read, so phonehop has only the names of the lists to tell whose {what} are"));
        }
        if !self.others.is_empty() {
            let list: Vec<String> = self.others.into_iter().collect();
            notes.push(format!("{what} of another server ({}) go to the phone itself; an account for that server on the new phone would bring them a second time", list.join(", ")));
        }
        if !self.unknown.is_empty() {
            let list: Vec<String> = self.unknown.iter().map(|n| format!("\"{n}\"")).collect();
            notes.push(format!("phonehop cannot tell which account {what} in {} belong to. They go to the phone itself; if it is Google or another server, that account on the new phone would bring them a second time", list.join(", ")));
        }
        notes
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::iphone::test_backup::TestBackup;

    /// An iCloud, a Google and an Exchange account, as iOS keeps them.
    pub const SQL: &str = "
        CREATE TABLE ZACCOUNTTYPE (Z_PK INTEGER PRIMARY KEY, ZIDENTIFIER VARCHAR);
        CREATE TABLE ZACCOUNT (Z_PK INTEGER PRIMARY KEY, ZACCOUNTTYPE INTEGER, ZPARENTACCOUNT INTEGER, ZIDENTIFIER VARCHAR, ZUSERNAME VARCHAR);
        INSERT INTO ZACCOUNTTYPE VALUES (1, 'com.apple.account.AppleAccount'), (2, 'com.apple.account.Google'), (3, 'com.apple.account.CardDAV');
        INSERT INTO ZACCOUNT VALUES (1, 1, NULL, 'A-APPLE', 'x'), (2, 2, NULL, 'A-GOOGLE', 'x'),
            (3, 3, 1, 'A-APPLE-CARDS', NULL), (4, 3, 2, 'A-GOOGLE-CARDS', NULL), (5, 3, 5, 'A-LOOP', NULL),
            (6, 3, NULL, 'A-OWN-CARDS', NULL);";
    pub const PATH: &str = ACCOUNTS;

    fn accounts(b: TestBackup) -> Accounts {
        let tmp = tempfile::tempdir().unwrap();
        b.write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        Accounts::read(&b).unwrap()
    }

    #[test]
    fn whose_a_list_is() {
        let more = "INSERT INTO ZACCOUNTTYPE VALUES (4, 'com.apple.account.Yahoo'), (5, 'com.apple.account.CalDAVLegacy'), (6, 'com.apple.account.OnMyDevice');
            INSERT INTO ZACCOUNT VALUES (7, 4, NULL, 'A-YAHOO', 'x'), (8, 5, 7, 'A-YAHOO-CARDS', NULL), (9, 5, NULL, 'A-OLD', NULL),
                (10, 6, NULL, 'A-DEVICE', NULL), (11, 99, NULL, 'A-NO-TYPE', NULL);";
        let a = accounts(TestBackup::new().database(HOME, PATH, &format!("{SQL}{more}")));
        assert!(!a.unreadable);
        let google = Whose::Account(GOOGLE.into());
        let exchange = Whose::Account(EXCHANGE.into());
        for (kind, identifier, name, whose) in [
            (4, "A-GOOGLE-CARDS", "Card", &google),
            (4, "A-APPLE-CARDS", "Card", &Whose::Phone),
            (0, "A-DEVICE", "Local", &Whose::Phone),
            (4, "A-OWN-CARDS", "Card", &Whose::OtherServer),
            (4, "A-LOOP", "Card", &Whose::OtherServer),
            // Neither CardDAV nor CalDAV by its name.
            (4, "A-YAHOO-CARDS", "Card", &Whose::OtherServer),
            (4, "A-OLD", "Card", &Whose::OtherServer),
            (1, "", "Work", &exchange),
            (0, "", "", &Whose::Phone),
            (0, "?", "Local", &Whose::Phone),
            (4, "?", "Card", &Whose::Unknown),
            (4, "A-NO-TYPE", "Card", &Whose::Unknown),
            // Only the name is left to go by.
            (2, "?", "Gmail", &google),
            (2, "?", "iCloud", &Whose::Phone),
        ] {
            assert_eq!(
                &a.whose(kind, &["", identifier], name),
                whose,
                "{identifier} {name}"
            );
        }
    }

    #[test]
    fn accounts_that_cannot_be_read_are_not_the_same_as_none() {
        assert!(
            !accounts(TestBackup::new()).unreadable,
            "a plain backup may have none"
        );
        for damaged in [
            TestBackup::new().file(HOME, PATH, b"damaged", 1),
            TestBackup::new().database(HOME, PATH, "CREATE TABLE ZOTHER (Z_PK)"),
        ] {
            let a = accounts(damaged);
            assert!(a.unreadable);
            assert_eq!(a.whose(4, &["A"], "Card"), Whose::Unknown);
        }
    }

    #[test]
    fn a_stop_is_no_damage() {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, PATH, SQL)
            .write(tmp.path());
        let stop = crate::stop::StopFlag::default();
        let b = IphoneBackup::open(tmp.path(), None, &stop).unwrap();
        stop.stop();
        assert!(matches!(Accounts::read(&b), Err(crate::Error::Stopped)));
    }
}
