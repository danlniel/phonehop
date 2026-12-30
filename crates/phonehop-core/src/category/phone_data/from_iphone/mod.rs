//! Contacts, calls, calendars and messages of an iPhone, as phonehop writes those of a phone: a
//! restore and an export see no difference.

use crate::category::phone_data::{Copied, Count};
use crate::format::part_writer::PartSeriesWriter;
use crate::iphone::{HOME, IphoneBackup};
use crate::model::category::CategoryId;
use crate::{Error, Result};

mod accounts;
pub mod calendar;
pub mod calls;
pub mod contacts;
pub mod messages;
mod repeats;

/// How many of one kind `copy` will write.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub all: u64,
    /// Of messages: how many become an MMS, and the size of their files.
    pub pictures: Option<u64>,
    pub bytes: u64,
}

/// None: the backup has none of this kind, not even an empty list. `here`: the zone of this
/// computer.
pub fn count(kind: CategoryId, b: &IphoneBackup, here: &str) -> Result<Option<Counted>> {
    let store = match kind {
        CategoryId::Contacts => contacts::BOOK,
        CategoryId::Calls => calls::HISTORY,
        CategoryId::Calendar => calendar::CALENDARS,
        CategoryId::Messages => messages::STORE,
        _ => return Ok(None),
    };
    if !b.has(HOME, store) {
        return Ok(None);
    }
    let all = match kind {
        CategoryId::Contacts => contacts::count(b)?,
        CategoryId::Calls => calls::count(b)?,
        CategoryId::Calendar => calendar::count(b, here)?,
        _ => return messages::count(b).map(Some),
    };
    Ok(Some(Counted {
        all,
        ..Counted::default()
    }))
}

/// Puts everything of one kind into its series.
pub fn copy(
    kind: CategoryId,
    b: &IphoneBackup,
    w: &mut PartSeriesWriter,
    count: &mut Count,
    here: &str,
) -> Result<Copied> {
    match kind {
        CategoryId::Contacts => contacts::copy(b, w, count),
        CategoryId::Calls => calls::copy(b, w, count),
        CategoryId::Calendar => calendar::copy(b, w, count, here),
        CategoryId::Messages => messages::copy(b, w, count),
        other => Err(Error::Usage(format!(
            "{} does not come from an iPhone backup",
            other.id()
        ))),
    }
}

fn database(b: &IphoneBackup, name: &str, path: &str) -> Result<crate::iphone::database::Database> {
    let missing = || Error::Format(format!("{name} are not in this iPhone backup"));
    b.database(name, HOME, path)?.ok_or_else(missing)
}

/// What does not go to the phone, for people to read.
fn left_out(n: u64, one_and_many: [&str; 2], why: &str) -> Option<String> {
    note(n, one_and_many, why).map(|n| format!("left out: {n}"))
}

/// "3 contacts were …": only when there are any.
fn note(n: u64, one_and_many: [&str; 2], what: &str) -> Option<String> {
    let [one, many] = one_and_many;
    (n > 0).then(|| format!("{n} {} {what}", if n == 1 { one } else { many }))
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::path::Path;

    use super::*;
    use crate::category::shared_storage::iphone as photos;
    use crate::format::part_reader::SeriesReader;
    use crate::iphone::CAMERA_ROLL;
    use crate::iphone::database::Database;
    use crate::iphone::made_up::iphone;
    use crate::iphone::stored_file::StoredFile;
    use crate::iphone::test_backup::TestBackup;
    use crate::stop::StopFlag;
    use crate::test_support::part_spec;

    /// What `copy` writes, file by file.
    pub fn written(
        kind: CategoryId,
        b: &IphoneBackup,
        here: &str,
    ) -> (Copied, Vec<(String, Vec<u8>)>) {
        written_while(kind, b, here, &mut |_| {})
    }

    /// `count` is told after each entry, and can do something meanwhile.
    pub fn written_while(
        kind: CategoryId,
        b: &IphoneBackup,
        here: &str,
        count: &mut Count,
    ) -> (Copied, Vec<(String, Vec<u8>)>) {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), kind.id(), kind));
        let copied = copy(kind, b, &mut w, count, here).unwrap();
        let parts = w.finish().unwrap();
        let series = SeriesReader::new(tmp.path(), &parts, None);
        let mut files = Vec::new();
        for part in &parts {
            let mut archive = series.open(part).unwrap();
            for entry in archive.entries().unwrap() {
                let mut entry = entry.unwrap();
                let path = entry.path().unwrap().to_string_lossy().into_owned();
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                files.push((path, data));
            }
        }
        (copied, files)
    }

    /// Without these columns, something people care about would be missing.
    const NEEDED: [(&str, &str, &[&str]); 21] = [
        (
            "AddressBook/AddressBook.sqlitedb",
            "ABPerson",
            &[
                "First",
                "Last",
                "Organization",
                "Note",
                "Birthday",
                "StoreID",
            ],
        ),
        (
            "AddressBook/AddressBook.sqlitedb",
            "ABMultiValue",
            &["record_id", "property", "label", "value"],
        ),
        (
            "AddressBook/AddressBook.sqlitedb",
            "ABMultiValueEntry",
            &["parent_id", "key", "value"],
        ),
        (
            "AddressBook/AddressBook.sqlitedb",
            "ABMultiValueLabel",
            &["value"],
        ),
        (
            "AddressBook/AddressBook.sqlitedb",
            "ABStore",
            &["Name", "Type", "AccountID"],
        ),
        (
            "AddressBook/AddressBook.sqlitedb",
            "ABAccount",
            &["AccountIdentifier"],
        ),
        (
            "Calendar/Calendar.sqlitedb",
            "Store",
            &["name", "type", "external_id", "persistent_id"],
        ),
        (
            "Calendar/Calendar.sqlitedb",
            "Calendar",
            &["store_id", "title", "color"],
        ),
        (
            "Calendar/Calendar.sqlitedb",
            "CalendarItem",
            &[
                "summary",
                "start_date",
                "start_tz",
                "end_date",
                "all_day",
                "calendar_id",
                "orig_item_id",
                "entity_type",
                "hidden",
            ],
        ),
        (
            "Calendar/Calendar.sqlitedb",
            "Recurrence",
            &[
                "frequency",
                "interval",
                "count",
                "end_date",
                "specifier",
                "owner_id",
            ],
        ),
        (
            "Calendar/Calendar.sqlitedb",
            "ExceptionDate",
            &["owner_id", "date"],
        ),
        (
            "Calendar/Calendar.sqlitedb",
            "Alarm",
            &["trigger_interval", "calendaritem_owner_id"],
        ),
        (
            "CallHistoryDB/CallHistory.storedata",
            "ZCALLRECORD",
            &["ZDATE", "ZDURATION", "ZADDRESS", "ZORIGINATED", "ZANSWERED"],
        ),
        (
            "Accounts/Accounts3.sqlite",
            "ZACCOUNT",
            &["ZIDENTIFIER", "ZACCOUNTTYPE", "ZPARENTACCOUNT"],
        ),
        (
            "Accounts/Accounts3.sqlite",
            "ZACCOUNTTYPE",
            &["ZIDENTIFIER"],
        ),
        (
            "SMS/sms.db",
            "message",
            &[
                "guid",
                "text",
                "attributedBody",
                "handle_id",
                "date",
                "is_from_me",
                "is_read",
                "associated_message_type",
            ],
        ),
        ("SMS/sms.db", "handle", &["id"]),
        ("SMS/sms.db", "chat_handle_join", &["chat_id", "handle_id"]),
        (
            "SMS/sms.db",
            "chat_message_join",
            &["chat_id", "message_id"],
        ),
        (
            "SMS/sms.db",
            "attachment",
            &["guid", "filename", "mime_type", "transfer_name"],
        ),
        (
            "../Media/PhotoData/Photos.sqlite",
            "ZASSET",
            &[
                "ZDIRECTORY",
                "ZFILENAME",
                "ZDATECREATED",
                "ZTRASHEDSTATE",
                "ZHIDDEN",
                "ZADDITIONALATTRIBUTES",
            ],
        ),
    ];

    /// The newest iOS there is, without an iPhone. `PHONEHOP_SIMULATOR`: the folder `data` of a
    /// simulator that was started once.
    #[test]
    #[ignore = "needs a simulator of an iPhone"]
    fn a_simulator_has_the_columns() {
        let data = std::env::var("PHONEHOP_SIMULATOR").expect("PHONEHOP_SIMULATOR is set");
        let library = Path::new(&data).join("Library");
        let (mut wrong, mut seen) = (Vec::new(), 0);
        for (file, table, wanted) in NEEDED {
            let path = library.join(file);
            if !path.is_file() {
                println!("not there: {file}");
                continue;
            }
            let log = path.with_file_name(format!(
                "{}-wal",
                path.file_name().unwrap().to_str().unwrap()
            ));
            let log = log.is_file().then(|| StoredFile::open(&log, None).unwrap());
            let main = StoredFile::open(&path, None).unwrap();
            let d = Database::read(file, main, log, &StopFlag::default()).unwrap();
            let has = d.columns(table).unwrap();
            seen += 1;
            let lacks = wanted.iter().filter(|c| !has.contains(**c));
            wrong.extend(lacks.map(|c| format!("{file}: {table}.{c}")));
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(seen > 10, "only {seen} tables were there");
    }

    #[test]
    fn a_made_up_iphone_has_what_it_says() {
        for password in [None, Some("pw")] {
            let tmp = tempfile::tempdir().unwrap();
            iphone(40, 10).password(password).write(tmp.path());
            let password = password.map(crate::format::Password::new);
            let b = IphoneBackup::open(tmp.path(), password.as_ref(), &StopFlag::default());
            let b = b.unwrap();
            for kind in [
                CategoryId::Contacts,
                CategoryId::Calls,
                CategoryId::Calendar,
                CategoryId::Messages,
            ] {
                let (copied, _) = written(kind, &b, "Europe/Berlin");
                let (all, pictures) = match kind {
                    CategoryId::Messages => (50, Some(10)),
                    _ => (40, None),
                };
                assert_eq!((copied.count, copied.picture_messages), (all, pictures));
                assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);
            }
            let found = photos::list(&b, false).unwrap();
            assert_eq!((found.files.len(), found.hidden), (40, 1));
        }
    }

    /// "0 contacts" would be a success, and somebody could give the iPhone away after it.
    #[test]
    fn a_database_without_its_table_is_an_error() {
        for (kind, path, table) in [
            (CategoryId::Contacts, contacts::BOOK, "ABPerson"),
            (CategoryId::Calls, calls::HISTORY, "ZCALLRECORD"),
            (CategoryId::Calendar, calendar::CALENDARS, "CalendarItem"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let sql =
                format!("CREATE TABLE {table}OfANewerIos (x); CREATE VIEW {table} AS SELECT 1;");
            let backup = TestBackup::new().database(HOME, path, &sql);
            backup.write(tmp.path());
            let b = IphoneBackup::open(tmp.path(), None, &StopFlag::default()).unwrap();
            let counted = count(kind, &b, "UTC").unwrap_err().to_string();
            assert!(counted.contains("does not know the layout"), "{counted}");
            let mut w = PartSeriesWriter::new(part_spec(tmp.path(), kind.id(), kind));
            let copied = copy(kind, &b, &mut w, &mut |_| {}, "UTC").err().unwrap();
            assert_eq!(copied.to_string(), counted);
        }
    }

    /// Without its people, a group would become many texts of one person; without its files, a
    /// message would come as if it had none.
    #[test]
    fn messages_need_all_of_their_tables() {
        const TABLES: [&str; 7] = [
            "message",
            "handle",
            "chat",
            "chat_handle_join",
            "chat_message_join",
            "attachment",
            "message_attachment_join",
        ];
        for missing in [None].into_iter().chain(TABLES.map(Some)) {
            let there = TABLES.iter().filter(|t| Some(**t) != missing);
            let sql: String = there.map(|t| format!("CREATE TABLE {t} (x);")).collect();
            let tmp = tempfile::tempdir().unwrap();
            let backup = TestBackup::new().database(HOME, messages::STORE, &sql);
            backup.write(tmp.path());
            let b = IphoneBackup::open(tmp.path(), None, &StopFlag::default()).unwrap();
            let counted = count(CategoryId::Messages, &b, "UTC");
            assert_eq!(counted.is_ok(), missing.is_none(), "{missing:?}");
            if let Err(e) = counted {
                assert!(e.to_string().contains("does not know the layout"), "{e}");
            }
        }
    }

    /// One long text that many rows name would be there once for each of them: a small file
    /// could fill the memory.
    #[test]
    fn a_text_that_many_rows_name_cannot_fill_the_memory() {
        let long = "zeroblob(1000000)";
        let many = |row: &str| {
            format!(
                "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT 200) INSERT INTO {row} FROM r;"
            )
        };
        let people = "CREATE TABLE ABPerson (First); INSERT INTO ABPerson VALUES ('Ada'); CREATE TABLE ABMultiValueLabel (value); CREATE TABLE ABMultiValue (record_id, property, label, value);";
        let events = "CREATE TABLE Calendar (title); INSERT INTO Calendar VALUES ('x'); CREATE TABLE CalendarItem (start_date, calendar_id, entity_type, location_id);";
        for (what, kind, sql) in [
            (
                "a label",
                CategoryId::Contacts,
                format!(
                    "{people} INSERT INTO ABMultiValueLabel VALUES ({long}); {}",
                    many("ABMultiValue SELECT 1, 3, 1, n")
                ),
            ),
            (
                "a part of an address",
                CategoryId::Contacts,
                format!(
                    "{people} CREATE TABLE ABMultiValueEntryKey (value); INSERT INTO ABMultiValueEntryKey VALUES ({long}); CREATE TABLE ABMultiValueEntry (parent_id, key, value); {}",
                    many("ABMultiValueEntry SELECT n, 1, 'x'")
                ),
            ),
            (
                "a group",
                CategoryId::Contacts,
                format!(
                    "{people} CREATE TABLE ABGroup (Name); INSERT INTO ABGroup VALUES ({long}); CREATE TABLE ABGroupMembers (group_id, member_type, member_id); {}",
                    many("ABGroupMembers SELECT 1, 0, 1")
                ),
            ),
            (
                "a place",
                CategoryId::Calendar,
                format!(
                    "{events} CREATE TABLE Location (title); INSERT INTO Location VALUES ({long}); {}",
                    many("CalendarItem SELECT 0, 1, 2, 1")
                ),
            ),
            (
                "a guest",
                CategoryId::Calendar,
                format!(
                    "{events} CREATE TABLE Identity (display_name); INSERT INTO Identity VALUES ({long}); CREATE TABLE Participant (owner_id, email, identity_id); {}",
                    many("Participant SELECT 1, 'a@example.com', 1")
                ),
            ),
        ] {
            let path = match kind {
                CategoryId::Contacts => contacts::BOOK,
                _ => calendar::CALENDARS,
            };
            let tmp = tempfile::tempdir().unwrap();
            TestBackup::new()
                .database(HOME, path, &sql)
                .write(tmp.path());
            let b = IphoneBackup::open(tmp.path(), None, &StopFlag::default()).unwrap();
            let mut w = PartSeriesWriter::new(part_spec(tmp.path(), kind.id(), kind));
            let copied = copy(kind, &b, &mut w, &mut |_| {}, "UTC");
            assert!(copied.is_err(), "{what}");
        }
    }

    /// A real encrypted backup of an iPhone 8 with iOS 15.3.1, which Digital Corpora publishes
    /// for tests: `PHONEHOP_IPHONE_BACKUP` is its folder, `PHONEHOP_PASSWORD` its password.
    #[test]
    #[ignore = "needs the public backup of an iPhone"]
    fn the_public_backup_converts() {
        let of = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let password = crate::format::Password::new(of("PHONEHOP_PASSWORD"));
        let folder = of("PHONEHOP_IPHONE_BACKUP");
        let started = std::time::Instant::now();
        let b = IphoneBackup::open(folder.as_ref(), Some(&password), &StopFlag::default());
        let b = b.unwrap();
        println!("opened in {:?}", started.elapsed());
        assert_eq!(b.facts().ios, "15.3.1");
        for (kind, all) in [
            (CategoryId::Contacts, 9),
            (CategoryId::Calls, 22),
            (CategoryId::Calendar, 4),
            (CategoryId::Messages, 43),
        ] {
            let (copied, _) = written(kind, &b, "America/New_York");
            println!("{kind:?}: {:?}", copied.warnings);
            assert_eq!(copied.count, all, "{kind:?}");
        }
        let found = photos::list(&b, false).unwrap();
        println!("photos: {:?}", found.notes);
        assert_eq!(found.files.len(), 150);
        for photo in &found.files {
            let Some(from) = &photo.from else { continue };
            let mut file = b.open_file(CAMERA_ROLL, from).unwrap();
            let said = file.len();
            let read = std::io::copy(&mut file, &mut std::io::sink()).unwrap();
            assert_eq!(read, said, "{from}");
            assert!(
                photo.bytes - read <= 16,
                "only the end of the encryption: {from}"
            );
        }
    }
}
