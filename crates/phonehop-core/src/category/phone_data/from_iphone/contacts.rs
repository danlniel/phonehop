//! The contacts of an iPhone.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::Result;
use crate::category::phone_data::converted::{left_out, note};
use crate::category::phone_data::from_iphone::accounts::{Accounts, Told, Whose};
use crate::category::phone_data::from_iphone::database;
use crate::category::phone_data::text_files::TextFiles;
use crate::category::phone_data::vcard::{self, Contact, ITEM};
use crate::category::phone_data::{Copied, Count, Row};
use crate::format::part_writer::PartSeriesWriter;
use crate::iphone::database::{self as db, Database};
use crate::iphone::{HOME, IphoneBackup};
use crate::plist::unix;

pub const BOOK: &str = "Library/AddressBook/AddressBook.sqlitedb";
const PICTURES: &str = "Library/AddressBook/AddressBookImages.sqlitedb";

const PERSON: [&str; 16] = [
    "First",
    "Last",
    "Middle",
    "Prefix",
    "Suffix",
    "FirstPhonetic",
    "MiddlePhonetic",
    "LastPhonetic",
    "Nickname",
    "Organization",
    "Department",
    "JobTitle",
    "Note",
    "Birthday",
    "StoreID",
    "guid",
];
/// What Apple writes for a birthday without a year.
const NO_YEAR: &str = "1604";

/// A kind of value with a label, by its number in `ABMultiValue`.
struct Kind {
    property: i64,
    mime: &'static str,
    /// Apple's labels, and Android's types for them. Any other label is kept as text.
    types: &'static [(&'static str, i64)],
}

const PHONE: i64 = 3;
const EMAIL: i64 = 4;
const ADDRESS: i64 = 5;
const MESSENGER: i64 = 13;
const PROFILE: i64 = 46;

const KINDS: [Kind; 6] = [
    Kind {
        property: PHONE,
        mime: "phone_v2",
        types: &[
            ("Home", 1),
            ("Mobile", 2),
            ("iPhone", 2),
            ("Work", 3),
            ("WorkFAX", 4),
            ("HomeFAX", 5),
            ("Pager", 6),
            ("Other", 7),
            ("Main", 12),
            ("OtherFAX", 13),
        ],
    },
    Kind {
        property: EMAIL,
        mime: "email_v2",
        types: &[("Home", 1), ("Work", 2), ("Other", 3)],
    },
    Kind {
        property: ADDRESS,
        mime: "postal-address_v2",
        types: &[("Home", 1), ("Work", 2), ("Other", 3)],
    },
    Kind {
        property: 22,
        mime: "website",
        types: &[("HomePage", 1), ("Home", 4), ("Work", 5), ("Other", 7)],
    },
    Kind {
        property: 12,
        mime: "contact_event",
        types: &[("Anniversary", 1), ("Other", 2)],
    },
    Kind {
        property: 23,
        mime: "relation",
        types: &[
            ("Assistant", 1),
            ("Brother", 2),
            ("Child", 3),
            ("Father", 5),
            ("Friend", 6),
            ("Manager", 7),
            ("Mother", 8),
            ("Parent", 9),
            ("Partner", 10),
            ("Sister", 13),
            ("Spouse", 14),
        ],
    },
];

/// The parts of an address, and Android's columns for them.
const ADDRESS_PARTS: [(&str, &str); 5] = [
    ("Street", "data4"),
    ("City", "data7"),
    ("State", "data8"),
    ("ZIP", "data9"),
    ("Country", "data10"),
];

fn row(mime: &str, columns: &[(&str, &str)]) -> Row {
    let filled = columns.iter().filter(|(_, v)| !v.is_empty());
    let mut row: Row = filled
        .map(|(k, v)| (k.to_string(), Value::from(*v)))
        .collect();
    row.insert("mimetype".into(), format!("{ITEM}{mime}").into());
    row
}

/// Chinese, Japanese and Korean names have the family first, and no spaces.
fn is_east_asian(name: &str) -> bool {
    let of = |c: char| matches!(u32::from(c), 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff);
    !name.is_empty() && name.chars().filter(|c| !c.is_whitespace()).all(of)
}

/// The name as Android shows it. A contact that Google already brought is known by it.
fn shown(prefix: &str, first: &str, middle: &str, last: &str, suffix: &str) -> String {
    let together = [last, first, middle].concat();
    if is_east_asian(&together) && prefix.is_empty() && suffix.is_empty() {
        return together;
    }
    let parts = [prefix, first, middle, last];
    let filled: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
    match (filled.join(" "), suffix) {
        (name, "") => name,
        (name, suffix) if name.is_empty() => suffix.into(),
        (name, suffix) => format!("{name}, {suffix}"),
    }
}

/// Apple's seconds as a day; `--05-17` without a year.
fn day(seconds: &str) -> Option<String> {
    let at = unix(seconds.trim().parse().ok()?)?;
    let at = jiff::Timestamp::from_second(at).ok()?;
    let day = at.strftime("%Y-%m-%d").to_string();
    Some(match day.strip_prefix(NO_YEAR) {
        Some(day) => format!("-{day}"),
        None => day,
    })
}

/// The rows that a contact has once.
fn own_rows(r: &db::Row) -> Vec<Row> {
    let of = |column: &str| r.text(column).trim().to_string();
    let (prefix, first, middle) = (of("Prefix"), of("First"), of("Middle"));
    let (last, suffix) = (of("Last"), of("Suffix"));
    let name = shown(&prefix, &first, &middle, &last, &suffix);
    let mut rows = Vec::new();
    if !name.is_empty() {
        rows.push(row(
            "name",
            &[
                ("data1", &name),
                ("data2", &first),
                ("data3", &last),
                ("data4", &prefix),
                ("data5", &middle),
                ("data6", &suffix),
                ("data7", &of("FirstPhonetic")),
                ("data8", &of("MiddlePhonetic")),
                ("data9", &of("LastPhonetic")),
            ],
        ));
    }
    let (company, part, job) = (of("Organization"), of("Department"), of("JobTitle"));
    if ![&company, &part, &job].iter().all(|t| t.is_empty()) {
        rows.push(row(
            "organization",
            &[("data1", &company), ("data4", &job), ("data5", &part)],
        ));
    }
    for (mime, column) in [("nickname", "Nickname"), ("note", "Note")] {
        let text = r.text(column);
        if !text.trim().is_empty() {
            rows.push(row(mime, &[("data1", &text)]));
        }
    }
    if let Some(day) = day(&r.text("Birthday")) {
        let mut birthday = row("contact_event", &[("data1", &day)]);
        birthday.insert("data2".into(), 3.into());
        rows.push(birthday);
    }
    rows
}

/// What a label is without Apple's marks around it: `_$!<Mobile>!$_`.
fn plain(label: &str) -> &str {
    let inside = label.strip_prefix("_$!<");
    inside.and_then(|l| l.strip_suffix(">!$_")).unwrap_or(label)
}

/// Rows of numbers and texts, such as the labels.
fn texts(d: &Database, table: &str) -> Result<HashMap<i64, String>> {
    let mut all = HashMap::new();
    d.each(table, &["value"], |r| {
        all.insert(r.id, r.text("value"));
        Ok(())
    })?;
    Ok(all)
}

/// The values with labels, by the number of their contact.
#[derive(Default)]
struct Values {
    rows: HashMap<i64, Vec<Row>>,
    /// How many have something in them that phonehop does not know.
    unknown: HashMap<i64, u64>,
}

fn labelled(d: &Database) -> Result<Values> {
    let labels = texts(d, "ABMultiValueLabel")?;
    let names = texts(d, "ABMultiValueEntryKey")?;
    let mut parts: HashMap<i64, BTreeMap<String, String>> = HashMap::new();
    d.each("ABMultiValueEntry", &["parent_id", "key", "value"], |r| {
        let name = r.int("key").and_then(|k| names.get(&k));
        if let (Some(of), Some(name)) = (r.int("parent_id"), name) {
            let parts = parts.entry(of).or_default();
            parts.insert(d.shared(name)?, r.text("value"));
        }
        Ok(())
    })?;
    let mut all = Values::default();
    let wanted = ["record_id", "property", "label", "value"];
    d.each("ABMultiValue", &wanted, |r| {
        let (Some(of), Some(property)) = (r.int("record_id"), r.int("property")) else {
            return Ok(());
        };
        let label = r.int("label").and_then(|l| labels.get(&l));
        let label = d.shared(label.map_or("", |l| plain(l)))?;
        let empty = BTreeMap::new();
        let parts = parts.get(&r.id).unwrap_or(&empty);
        let text = r.text("value");
        match value(property, &label, &text, parts) {
            Some(row) => all.rows.entry(of).or_default().push(row),
            None if text.is_empty() && parts.values().all(String::is_empty) => {}
            None => *all.unknown.entry(of).or_default() += 1,
        }
        Ok(())
    })?;
    Ok(all)
}

fn value(property: i64, label: &str, text: &str, parts: &BTreeMap<String, String>) -> Option<Row> {
    let part = |name: &str| parts.get(name).map_or("", String::as_str);
    if matches!(property, MESSENGER | PROFILE) {
        // Android's row for a messenger, with the user's own word for which one.
        let who = [part("username"), part("url"), text];
        let who = who.into_iter().find(|w| !w.is_empty())?;
        let service = [part("service"), label];
        let service = service.into_iter().find(|s| !s.is_empty()).unwrap_or("");
        let mut row = row("im", &[("data1", who), ("data6", service)]);
        row.insert("data5".into(), (-1).into());
        return Some(row);
    }
    let kind = KINDS.iter().find(|k| k.property == property)?;
    let mut row = match kind.mime {
        "postal-address_v2" => {
            let columns = ADDRESS_PARTS.map(|(name, column)| (column, part(name)));
            let lines = columns.iter().map(|(_, v)| *v).filter(|v| !v.is_empty());
            let whole = lines.collect::<Vec<_>>().join("\n");
            if whole.is_empty() {
                return None;
            }
            row(kind.mime, &[&columns[..], &[("data1", &whole)]].concat())
        }
        "contact_event" => row(kind.mime, &[("data1", &day(text)?)]),
        _ if text.is_empty() => return None,
        _ => row(kind.mime, &[("data1", text)]),
    };
    let known = kind
        .types
        .iter()
        .find(|(l, _)| l.eq_ignore_ascii_case(label));
    let other = kind.types.iter().find(|(l, _)| *l == "Other");
    let of_type = match (known, label) {
        (Some((_, n)), _) => *n,
        (None, "") => other.map_or(0, |(_, n)| *n),
        (None, own) => {
            row.insert("data3".into(), own.into());
            0
        }
    };
    row.insert("data2".into(), of_type.into());
    Some(row)
}

/// The names of the groups of each contact.
fn groups(d: &Database) -> Result<HashMap<i64, Vec<String>>> {
    let mut names = HashMap::new();
    d.each("ABGroup", &["Name"], |r| {
        names.insert(r.id, r.text("Name"));
        Ok(())
    })?;
    let mut of: HashMap<i64, Vec<String>> = HashMap::new();
    let wanted = ["group_id", "member_type", "member_id"];
    d.each("ABGroupMembers", &wanted, |r| {
        const PERSON: i64 = 0;
        let name = r.int("group_id").and_then(|g| names.get(&g));
        if let (Some(PERSON), Some(who), Some(name)) =
            (r.int("member_type"), r.int("member_id"), name)
        {
            of.entry(who).or_default().push(d.shared(name)?);
        }
        Ok(())
    })?;
    Ok(of)
}

/// Where the best picture of each contact is: one at a time is read, since all of them can be
/// large.
struct Pictures {
    database: Option<Database>,
    best: HashMap<i64, (&'static str, i64)>,
    unknown: u64,
}

impl Pictures {
    fn read(b: &IphoneBackup) -> Result<Pictures> {
        let database = b.database("the pictures of the contacts", HOME, PICTURES)?;
        let (mut best, mut sizes) = (HashMap::new(), HashMap::new());
        let mut unknown = HashMap::new();
        for table in ["ABFullSizeImage", "ABThumbnailImage"] {
            let Some(d) = &database else { break };
            d.each(table, &["record_id", "data"], |r| {
                let (Some(who), data) = (r.int("record_id"), r.bytes("data")) else {
                    return Ok(());
                };
                // Older ones are also there as bare pixels, which nothing else can read.
                if !data.starts_with(b"\xff\xd8\xff") && !data.starts_with(b"\x89PNG") {
                    unknown.insert(who, ());
                    return Ok(());
                }
                let before = sizes.get(&who).copied();
                if before.is_none_or(|(t, n)| t == table && n < data.len()) {
                    sizes.insert(who, (table, data.len()));
                    best.insert(who, (table, r.id));
                }
                Ok(())
            })?;
        }
        unknown.retain(|who, ()| !best.contains_key(who));
        Ok(Pictures {
            unknown: unknown.len() as u64,
            database,
            best,
        })
    }

    fn of(&self, contact: i64) -> Result<Vec<u8>> {
        let mut picture = Vec::new();
        if let (Some(d), Some((table, id))) = (&self.database, self.best.get(&contact)) {
            d.at(table, *id, &["data"], |r| {
                picture = r.bytes("data").to_vec();
                Ok(())
            })?;
        }
        Ok(picture)
    }
}

/// Whose each list of contacts is, and its name.
fn stores(d: &Database, accounts: &Accounts) -> Result<HashMap<i64, (Whose, String)>> {
    let mut identifiers = HashMap::new();
    d.each("ABAccount", &["AccountIdentifier"], |r| {
        identifiers.insert(r.id, r.text("AccountIdentifier"));
        Ok(())
    })?;
    let mut stores = HashMap::new();
    d.each("ABStore", &["Name", "Type", "AccountID"], |r| {
        let of = r.int("AccountID").and_then(|a| identifiers.get(&a));
        let of = d.shared(of.map_or("", String::as_str))?;
        let name = r.text("Name");
        let whose = accounts.whose(r.int("Type").unwrap_or(0), &[&of], &name);
        stores.insert(r.id, (whose, name));
        Ok(())
    })?;
    Ok(stores)
}

/// How many `copy` will write.
pub fn count(b: &IphoneBackup) -> Result<u64> {
    let d = database(b, "the contacts", BOOK)?;
    let (values, mut n) = (labelled(&d)?, 0);
    d.each_of_main("ABPerson", &PERSON, |r| {
        n += u64::from(values.rows.contains_key(&r.id) || !own_rows(r).is_empty());
        Ok(())
    })?;
    Ok(n)
}

pub fn copy(b: &IphoneBackup, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let d = database(b, "the contacts", BOOK)?;
    let accounts = Accounts::read(b)?;
    let stores = stores(&d, &accounts)?;
    let mut servers = Told::new(&accounts);
    let (mut values, mut groups) = (labelled(&d)?, groups(&d)?);
    // Without them the contacts are still worth having.
    let (pictures, no_pictures) = match Pictures::read(b) {
        Ok(p) => (Some(p), None),
        Err(e @ crate::Error::Stopped) => return Err(e),
        Err(e) => (None, Some(e.to_string())),
    };
    let mut files = TextFiles::new("contacts", "vcf");
    let mut copied = Copied::default();
    let (mut without_anything, mut unknown) = (0, 0);
    d.each_of_main("ABPerson", &PERSON, |r| {
        let mut rows = own_rows(r);
        rows.extend(values.rows.remove(&r.id).unwrap_or_default());
        if rows.is_empty() {
            without_anything += 1;
            return Ok(());
        }
        unknown += values.unknown.get(&r.id).copied().unwrap_or(0);
        let store = r.int("StoreID").and_then(|s| stores.get(&s));
        if let Some((whose, name)) = store {
            servers.add(whose, name);
        }
        let contact = Contact {
            account: match store {
                Some((Whose::Account(account), _)) => Some(account.clone()),
                _ => None,
            },
            starred: false,
            groups: groups.remove(&r.id).unwrap_or_default(),
            photo: pictures.as_ref().map_or(Ok(Vec::new()), |p| p.of(r.id))?,
            rows,
        };
        files.push(w, &vcard::write(&contact))?;
        copied.count += 1;
        copied.in_accounts += u64::from(contact.account.is_some());
        count(copied.count);
        Ok(())
    })?;
    files.finish(w)?;
    copied.warnings.extend(no_pictures);
    copied.warnings.extend(servers.notes("the contacts"));
    copied.warnings.extend(note(
        pictures.map_or(0, |p| p.unknown),
        ["contact", "contacts"],
        "came without the picture: phonehop does not know its format",
    ));
    copied.warnings.extend(left_out(
        unknown,
        ["entry", "entries"],
        "of contacts, of a kind that phonehop does not know",
    ));
    copied.warnings.extend(left_out(
        without_anything,
        ["contact", "contacts"],
        "without anything that phonehop knows",
    ));
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::from_iphone::accounts;
    use crate::category::phone_data::from_iphone::tests::written;
    use crate::iphone::test_backup::TestBackup;
    use crate::model::category::CategoryId;

    pub const SQL: &str = "
        CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, First TEXT, Last TEXT, Middle TEXT, Organization TEXT, Department TEXT, Note TEXT, Birthday TEXT, JobTitle TEXT, Nickname TEXT, Prefix TEXT, Suffix TEXT, StoreID INTEGER, guid TEXT);
        CREATE TABLE ABMultiValue (UID INTEGER PRIMARY KEY, record_id INTEGER, property INTEGER, identifier INTEGER, label INTEGER, value TEXT);
        CREATE TABLE ABMultiValueLabel (value TEXT, UNIQUE(value));
        CREATE TABLE ABMultiValueEntry (parent_id INTEGER, key INTEGER, value TEXT, UNIQUE(parent_id, key));
        CREATE TABLE ABMultiValueEntryKey (value TEXT, UNIQUE(value));
        CREATE TABLE ABStore (ROWID INTEGER PRIMARY KEY, Name TEXT, Type INTEGER, AccountID INTEGER DEFAULT -1);
        CREATE TABLE ABAccount (ROWID INTEGER PRIMARY KEY, AccountIdentifier TEXT);
        CREATE TABLE ABGroup (ROWID INTEGER PRIMARY KEY, Name TEXT, StoreID INTEGER);
        CREATE TABLE ABGroupMembers (UID INTEGER PRIMARY KEY, group_id INTEGER, member_type INTEGER, member_id INTEGER);
        INSERT INTO ABAccount VALUES (1, 'A-APPLE-CARDS'), (2, 'A-GOOGLE-CARDS'), (3, 'A-OWN-CARDS');
        INSERT INTO ABStore VALUES (0, 'Local', 0, -1), (1, 'Card', 4, 1), (2, 'Card', 4, 2), (3, 'Verein', 4, 3);
        INSERT INTO ABMultiValueLabel VALUES ('_$!<Mobile>!$_'), ('iPhone'), ('_$!<Work>!$_'), ('Ferienhaus'), ('_$!<Spouse>!$_');
        INSERT INTO ABMultiValueEntryKey VALUES ('Street'), ('City'), ('ZIP'), ('Country'), ('service'), ('username');
        INSERT INTO ABPerson (ROWID, First, Last, Prefix, Suffix, Organization, JobTitle, Note, Birthday, StoreID) VALUES
            (1, 'Ada', 'Grün', 'Dr.', 'MSc', 'Example GmbH', 'Chefin', 'Zeile 1' || char(10) || 'Zeile 2', '-12502555200', 1),
            (2, '小明', '王', NULL, NULL, NULL, NULL, NULL, '-519998400.0', 0),
            (3, 'From', 'Google', NULL, NULL, NULL, NULL, NULL, NULL, 2),
            (4, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0),
            (5, 'Vera', 'Verein', NULL, NULL, NULL, NULL, NULL, NULL, 3);
        INSERT INTO ABMultiValue VALUES (1, 1, 3, 0, 1, '+49 170 1234567'), (2, 1, 3, 1, 2, '030 1234'), (3, 1, 3, 2, 4, '0999'),
            (4, 1, 4, 0, 3, 'ada@example.com'), (5, 1, 5, 0, 4, NULL), (6, 1, 13, 0, NULL, NULL), (7, 1, 23, 0, 5, 'Bo'),
            (8, 2, 3, 0, NULL, '555 0100'), (9, 3, 3, 0, 1, '555 0101');
        INSERT INTO ABMultiValueEntry VALUES (5, 1, 'Hauptstr. 1'), (5, 2, 'Berlin'), (5, 3, '10115'), (5, 4, 'Deutschland'), (6, 5, 'Threema'), (6, 6, 'ADA12345');
        INSERT INTO ABGroup VALUES (1, 'Familie', 1);
        INSERT INTO ABGroupMembers VALUES (1, 1, 0, 1);";
    pub const PICTURES_SQL: &str = "
        CREATE TABLE ABFullSizeImage (record_id, crop_x, crop_y, crop_width, data);
        CREATE TABLE ABThumbnailImage (record_id, format, derived_from_format, data);
        INSERT INTO ABFullSizeImage VALUES (1, 0, 0, 0, x'ffd8ffe0'), (2, 0, 0, 0, x'00000018667479706865');
        INSERT INTO ABThumbnailImage VALUES (1, 0, 0, x'ffd8ffe000112233'), (3, 5, 0, x'0000000000');";

    #[test]
    fn contacts_as_android_keeps_them() {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, BOOK, SQL)
            .database(HOME, PICTURES, PICTURES_SQL)
            .database(HOME, accounts::tests::PATH, accounts::tests::SQL)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, files) = written(CategoryId::Contacts, &b, "UTC");
        let said = count(&b).unwrap();
        assert_eq!(said, copied.count, "what is said before is what comes");
        assert_eq!(
            (copied.count, copied.in_accounts),
            (4, 1),
            "an empty card is none"
        );
        assert_eq!(
            copied.warnings,
            [
                "the contacts of another server (Verein) go to the phone itself; an account for that server on the new phone would bring them a second time",
                "2 contacts came without the picture: phonehop does not know its format",
                "left out: 1 contact without anything that phonehop knows"
            ]
        );
        let cards = vcard::read(std::str::from_utf8(&files[0].1).unwrap()).unwrap();
        let of = |c: &Contact, kind: &str| -> Vec<Row> {
            let kind = format!("{ITEM}{kind}");
            c.rows
                .iter()
                .filter(|r| r["mimetype"] == kind)
                .cloned()
                .collect()
        };
        let ada = &cards[0];
        assert_eq!(
            (ada.account.clone(), &ada.groups[..]),
            (None, &["Familie".to_string()][..])
        );
        assert_eq!(
            ada.photo, b"\xff\xd8\xff\xe0",
            "the full picture before a thumbnail"
        );
        assert_eq!(of(ada, "name")[0]["data1"], "Dr. Ada Grün, MSc");
        let phones = of(ada, "phone_v2");
        assert_eq!(
            (&phones[0]["data2"], &phones[1]["data2"]),
            (&2.into(), &2.into())
        );
        assert_eq!(phones[2]["data3"], "Ferienhaus");
        assert_eq!(of(ada, "postal-address_v2")[0]["data7"], "Berlin");
        assert_eq!(of(ada, "im")[0]["data1"], "ADA12345");
        assert_eq!(of(ada, "relation")[0]["data2"], 14);
        assert_eq!(of(ada, "contact_event")[0]["data1"], "--10-23");
        assert_eq!(of(ada, "note")[0]["data1"], "Zeile 1\nZeile 2");
        assert_eq!(of(&cards[1], "name")[0]["data1"], "王小明");
        assert_eq!(of(&cards[1], "contact_event")[0]["data1"], "1984-07-10");
        assert_eq!(cards[2].account.as_deref(), Some("com.google"));
    }

    /// Such as a kind of a newer iOS: the iPhone shows it, and Android would not have it.
    #[test]
    fn what_phonehop_does_not_know_is_counted() {
        let tmp = tempfile::tempdir().unwrap();
        // Of contact 1: one of a kind that nobody knows, an empty one, a day that is none, and one
        // that has only parts. Contact 6 has nothing else, and there is no contact 77.
        let more = "INSERT INTO ABPerson (ROWID, StoreID) VALUES (6, 0);
            INSERT INTO ABMultiValue VALUES (20, 1, 99, 0, NULL, 'x'), (21, 1, 99, 0, NULL, NULL), (22, 1, 12, 0, NULL, 'soon'),
                (23, 1, 98, 0, NULL, NULL), (24, 6, 99, 0, NULL, 'x'), (25, 77, 99, 0, NULL, 'x');
            INSERT INTO ABMultiValueEntry VALUES (23, 2, 'x');";
        TestBackup::new()
            .database(HOME, BOOK, &format!("{SQL}{more}"))
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, _) = written(CategoryId::Contacts, &b, "UTC");
        assert_eq!((copied.count, count(&b).unwrap()), (4, 4));
        let told: Vec<&String> = copied
            .warnings
            .iter()
            .filter(|w| w.starts_with("left out"))
            .collect();
        assert_eq!(
            told,
            [
                "left out: 3 entries of contacts, of a kind that phonehop does not know",
                "left out: 2 contacts without anything that phonehop knows",
            ]
        );
    }

    /// Without the accounts nobody can tell iCloud's contacts from Google's. They come: twice is
    /// better than never. But people have to know it before they sign in.
    #[test]
    fn lists_of_an_unknown_account_say_that_they_may_come_twice() {
        let unknown = "phonehop cannot tell which account the contacts in \"Card\", \"Verein\" belong to. They go to the phone itself; if it is Google or another server, that account on the new phone would bring them a second time";
        let unreadable = "the accounts of this iPhone backup could not be read, so phonehop has only the names of the lists to tell whose the contacts are";
        let book = || TestBackup::new().database(HOME, BOOK, SQL);
        for (b, told) in [
            (book(), vec![unknown]),
            (
                book().file(HOME, accounts::tests::PATH, b"damaged", 1),
                vec![unreadable, unknown],
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            b.write(tmp.path());
            let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
            let (copied, _) = written(CategoryId::Contacts, &b, "UTC");
            assert_eq!((copied.count, copied.in_accounts), (4, 0));
            let about: Vec<&String> = copied
                .warnings
                .iter()
                .filter(|w| !w.starts_with("left out"))
                .collect();
            assert_eq!(about, told);
        }
    }

    /// Nothing of it comes, so nothing can come twice.
    #[test]
    fn an_empty_list_of_another_server_is_not_named() {
        let tmp = tempfile::tempdir().unwrap();
        let sql = format!("{SQL} DELETE FROM ABPerson WHERE StoreID = 3;");
        TestBackup::new()
            .database(HOME, BOOK, &sql)
            .database(HOME, accounts::tests::PATH, accounts::tests::SQL)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, _) = written(CategoryId::Contacts, &b, "UTC");
        assert_eq!(copied.warnings.len(), 1, "{:?}", copied.warnings);
    }

    #[test]
    fn days_with_and_without_a_year() {
        assert_eq!(day("0.0").as_deref(), Some("2001-01-01"));
        assert_eq!(day("-12525062400").as_deref(), Some("--02-06"));
        assert_eq!(day("soon"), None);
        assert_eq!(day("1e300"), None);
    }
}
