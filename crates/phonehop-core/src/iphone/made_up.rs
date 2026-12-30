//! A made-up iPhone with as many entries as a test wants, for whole jobs: the tests of the
//! program, and the emulators.

use crate::iphone::test_backup::TestBackup;
use crate::iphone::{CAMERA_ROLL, HOME, MEDIA};

/// One white pixel.
const PNG: &[u8] = b"\x89PNG\x0d\x0a\x1a\x0a\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x00\x00\x00\x00:~\x9bU\x00\x00\x00\x0aIDATx\x9cc\xf8\x0f\x00\x01\x01\x01\x00\xb18\xf6\x14\x00\x00\x00\x00IEND\xaeB`\x82";
/// 2026-01-01 as an iPhone counts: seconds since 2001.
const START: u64 = 788_918_400;

fn rows(count: u32, row: impl Fn(u32) -> String) -> String {
    let rows: Vec<String> = (1..=count).map(row).collect();
    rows.join(",")
}

fn number(n: u32) -> String {
    format!("+1555{n:07}")
}

/// `count` contacts, calls, events and photos, and `pictures` more messages with a picture than
/// the `count` texts, the first of them with a file of text beside it. One photo more is in the
/// Hidden album, one in Recently Deleted.
pub fn iphone(count: u32, pictures: u32) -> TestBackup {
    let people = rows(count, |n| format!("({n}, 'Person {n:04}', 'Example', 0)"));
    let numbers = rows(count, |n| format!("({n}, {n}, 3, 0, 1, '{}')", number(n)));
    let contacts = format!(
        "CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY, First TEXT, Last TEXT, StoreID INTEGER);
         CREATE TABLE ABMultiValue (UID INTEGER PRIMARY KEY, record_id INTEGER, property INTEGER, identifier INTEGER, label INTEGER, value TEXT);
         CREATE TABLE ABMultiValueLabel (value TEXT);
         CREATE TABLE ABStore (ROWID INTEGER PRIMARY KEY, Name TEXT, Type INTEGER, AccountID INTEGER);
         INSERT INTO ABStore VALUES (0, 'Local', 0, -1);
         INSERT INTO ABMultiValueLabel VALUES ('_$!<Mobile>!$_');
         INSERT INTO ABPerson VALUES {people};
         INSERT INTO ABMultiValue VALUES {numbers};"
    );
    let calls = rows(count, |n| {
        let (at, who) = (START + u64::from(n) * 600, number(n));
        format!("({n}, 1, 1, {}, {at}, {n}, 'C{n}', '{who}')", n % 2)
    });
    let calls = format!(
        "CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, ZANSWERED INTEGER, ZCALLTYPE INTEGER, ZORIGINATED INTEGER, ZDATE TIMESTAMP, ZDURATION FLOAT, ZUNIQUE_ID VARCHAR, ZADDRESS BLOB);
         INSERT INTO ZCALLRECORD VALUES {calls};"
    );
    let events = rows(count, |n| {
        let from = START + u64::from(n) * 86_400;
        let to = from + 3600;
        format!("({n}, 'Event {n}', {from}, 'Europe/Berlin', {to}, 0, 1, 2, 'E{n}')")
    });
    let events = format!(
        "CREATE TABLE Store (ROWID INTEGER PRIMARY KEY, name TEXT, type INTEGER);
         CREATE TABLE Calendar (ROWID INTEGER PRIMARY KEY, store_id INTEGER, title TEXT, color TEXT);
         CREATE TABLE CalendarItem (ROWID INTEGER PRIMARY KEY, summary TEXT, start_date REAL, start_tz TEXT, end_date REAL, all_day INTEGER, calendar_id INTEGER, entity_type INTEGER, unique_identifier TEXT);
         CREATE TABLE Recurrence (ROWID INTEGER PRIMARY KEY, frequency INTEGER, interval INTEGER, count INTEGER, specifier TEXT, owner_id INTEGER);
         INSERT INTO Recurrence VALUES (1, 3, 1, 3, 'D=0FR;S=1', 1);
         INSERT INTO Store VALUES (1, 'Default', 0);
         INSERT INTO Calendar VALUES (1, 1, 'phonehop e2e', '#FF2D55FF');
         INSERT INTO CalendarItem VALUES {events};"
    );
    let photos = rows(count + 2, |n| {
        let (deleted, hidden) = (u32::from(n == count + 2), u32::from(n == count + 1));
        let at = START + u64::from(n) * 3600;
        format!("({n}, 'DCIM/100APPLE', 'IMG_{n:04}.PNG', {at}, {deleted}, {hidden}, 3)")
    });
    let photos = format!(
        "CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, ZDIRECTORY VARCHAR, ZFILENAME VARCHAR, ZDATECREATED TIMESTAMP, ZTRASHEDSTATE INTEGER, ZHIDDEN INTEGER, ZSAVEDASSETTYPE INTEGER);
         INSERT INTO ZASSET VALUES {photos};"
    );
    let texts = rows(count + pictures, |n| {
        let at = (START + u64::from(n) * 60) * 1_000_000_000;
        let (mine, with_file) = (n % 2, u32::from(n > count));
        let who = 1 + (n - 1) % count;
        format!("({n}, 'M{n}', 'Text {n}', {who}, {at}, {mine}, 1, {mine}, {with_file})")
    });
    let chats = rows(count, |n| format!("({n}, {n})"));
    let of_chats = rows(count + pictures, |n| {
        format!("({}, {n})", 1 + (n - 1) % count)
    });
    let mut messages = format!(
        "CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT, handle_id INTEGER, date INTEGER, is_from_me INTEGER, is_read INTEGER, is_sent INTEGER, cache_has_attachments INTEGER);
         CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
         CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, display_name TEXT);
         CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, guid TEXT, filename TEXT, mime_type TEXT, transfer_name TEXT);
         CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
         CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER);
         CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
         INSERT INTO handle VALUES {};
         INSERT INTO chat VALUES {};
         INSERT INTO chat_handle_join VALUES {chats};
         INSERT INTO chat_message_join VALUES {of_chats};
         INSERT INTO message VALUES {texts};",
        rows(count, |n| format!("({n}, '{}')", number(n))),
        rows(count, |n| format!("({n}, '')")),
    );
    let mut b = TestBackup::new();
    if pictures > 0 {
        let files = rows(pictures, |n| {
            // With its own additions, Android has no room for so long a name.
            let name = format!("{}{n}.png", "ж".repeat(150));
            format!("({n}, 'F{n}', '~/Library/SMS/Attachments/{n}.png', 'image/png', '{name}')")
        });
        let of = rows(pictures, |n| format!("({}, {n})", count + n));
        let (first, notes) = (count + 1, pictures + 1);
        messages += &format!(
            "INSERT INTO attachment VALUES {files}, ({notes}, 'F{notes}', '~/Library/SMS/Attachments/notes.txt', 'text/plain', 'notes.txt');
             INSERT INTO message_attachment_join VALUES {of}, ({first}, {notes});"
        );
        b = b.file(
            MEDIA,
            "Library/SMS/Attachments/notes.txt",
            b"made-up notes\n",
            1,
        );
        for n in 1..=pictures {
            b = b.file(MEDIA, &format!("Library/SMS/Attachments/{n}.png"), PNG, 1);
        }
    }
    for n in 1..=count + 2 {
        b = b.file(
            CAMERA_ROLL,
            &format!("Media/DCIM/100APPLE/IMG_{n:04}.PNG"),
            PNG,
            1,
        );
    }
    b.database(HOME, "Library/AddressBook/AddressBook.sqlitedb", &contacts)
        .database(HOME, "Library/CallHistoryDB/CallHistory.storedata", &calls)
        .database(HOME, "Library/Calendar/Calendar.sqlitedb", &events)
        .database(HOME, "Library/SMS/sms.db", &messages)
        .database(CAMERA_ROLL, "Media/PhotoData/Photos.sqlite", &photos)
}
