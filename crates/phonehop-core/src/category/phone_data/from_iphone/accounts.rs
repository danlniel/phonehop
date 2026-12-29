//! Whose a contact or a calendar of an iPhone is. Android cannot sync iCloud, so iCloud's are
//! copied to the phone itself. Those of Google and Exchange come back when people sign in.

use std::collections::HashMap;

use crate::Result;
use crate::iphone::{HOME, IphoneBackup};

const ACCOUNTS: &str = "Library/Accounts/Accounts3.sqlite";
/// Android's type for Google's accounts.
const GOOGLE: &str = "com.google";
/// Any name but a phone's own: no Android phone has one type for all of these.
const EXCHANGE: &str = "exchange";

/// How an iPhone gets the entries of a list. The numbers are the same for contacts and
/// calendars.
const KIND_EXCHANGE: i64 = 1;

/// What the iPhone calls the type of each account, by its identifier.
#[derive(Default)]
pub struct Accounts(HashMap<String, String>);

impl Accounts {
    /// Without that database, or with a damaged one, only the names of the lists are left to go
    /// by.
    pub fn read(b: &IphoneBackup) -> Accounts {
        Accounts::from(b).unwrap_or_default()
    }

    fn from(b: &IphoneBackup) -> Result<Accounts> {
        let Some(d) = b.database("the accounts", HOME, ACCOUNTS)? else {
            return Ok(Accounts::default());
        };
        let mut types = HashMap::new();
        d.each("ZACCOUNTTYPE", &["ZIDENTIFIER"], |r| {
            types.insert(r.id, r.text("ZIDENTIFIER"));
            Ok(())
        })?;
        let mut all: HashMap<i64, (String, Option<i64>, Option<i64>)> = HashMap::new();
        let wanted = ["ZIDENTIFIER", "ZACCOUNTTYPE", "ZPARENTACCOUNT"];
        d.each("ZACCOUNT", &wanted, |r| {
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
        Ok(Accounts(found))
    }

    /// The type of the account that brings a list back. None: it is the phone's own. When
    /// nothing says whose it is, it is copied: twice is better than never.
    pub fn of(&self, kind: i64, identifier: &str, name: &str) -> Option<String> {
        if kind == KIND_EXCHANGE {
            return Some(EXCHANGE.into());
        }
        let says_google = |text: &str| {
            let text = text.to_lowercase();
            text.contains("google") || text.contains("gmail")
        };
        let google = match self.0.get(identifier) {
            Some(kind) => says_google(kind),
            None => says_google(name),
        };
        google.then(|| GOOGLE.into())
    }

    /// It is of a server that is neither Apple's, Google's nor Exchange: Android can have an
    /// account for it, but not by itself.
    pub fn is_other_server(&self, identifier: &str) -> bool {
        let kind = self.0.get(identifier).map(|k| k.to_lowercase());
        kind.is_some_and(|k| k.ends_with("carddav") || k.ends_with("caldav"))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// An iCloud, a Google and an Exchange account, as iOS keeps them.
    pub const SQL: &str = "
        CREATE TABLE ZACCOUNTTYPE (Z_PK INTEGER PRIMARY KEY, ZIDENTIFIER VARCHAR);
        CREATE TABLE ZACCOUNT (Z_PK INTEGER PRIMARY KEY, ZACCOUNTTYPE INTEGER, ZPARENTACCOUNT INTEGER, ZIDENTIFIER VARCHAR, ZUSERNAME VARCHAR);
        INSERT INTO ZACCOUNTTYPE VALUES (1, 'com.apple.account.AppleAccount'), (2, 'com.apple.account.Google'), (3, 'com.apple.account.CardDAV');
        INSERT INTO ZACCOUNT VALUES (1, 1, NULL, 'A-APPLE', 'x'), (2, 2, NULL, 'A-GOOGLE', 'x'),
            (3, 3, 1, 'A-APPLE-CARDS', NULL), (4, 3, 2, 'A-GOOGLE-CARDS', NULL), (5, 3, 5, 'A-LOOP', NULL),
            (6, 3, NULL, 'A-OWN-CARDS', NULL);";
    pub const PATH: &str = ACCOUNTS;

    #[test]
    fn only_google_and_exchange_bring_their_own_back() {
        use crate::iphone::test_backup::TestBackup;
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, PATH, SQL)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let a = Accounts::read(&b);
        assert_eq!(a.of(4, "A-APPLE-CARDS", "Card"), None);
        assert_eq!(
            a.of(4, "A-GOOGLE-CARDS", "Card").as_deref(),
            Some("com.google")
        );
        assert_eq!(a.of(4, "A-LOOP", "Card"), None);
        assert_eq!(a.of(4, "A-OWN-CARDS", "Card"), None);
        let other = ["A-OWN-CARDS", "A-APPLE-CARDS", "A-GOOGLE-CARDS", "?"];
        assert_eq!(
            other.map(|id| a.is_other_server(id)),
            [true, false, false, false]
        );
        assert_eq!(a.of(1, "", "Work").as_deref(), Some("exchange"));
        assert_eq!(a.of(0, "", ""), None);
        // Nothing but the name to go by.
        let none = Accounts::default();
        assert_eq!(none.of(2, "?", "Gmail").as_deref(), Some("com.google"));
        assert_eq!(none.of(2, "?", "iCloud"), None);
    }
}
