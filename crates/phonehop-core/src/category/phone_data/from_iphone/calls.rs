//! The call history of an iPhone. Only an encrypted backup has it.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::converted::left_out;
use crate::category::phone_data::from_iphone::database;
use crate::category::phone_data::text_files::TextFiles;
use crate::category::phone_data::{Copied, Count};
use crate::format::part_writer::PartSeriesWriter;
use crate::iphone::database as db;
use crate::iphone::{HOME, IphoneBackup};
use crate::plist::{APPLE_EPOCH, unix};

pub const HISTORY: &str = "Library/CallHistoryDB/CallHistory.storedata";
/// New calls, for as long as the iPhone has not been unlocked after a start.
const RECENT: &str = "Library/CallHistoryDB/CallHistoryTemp.storedata";

const CALLS: &str = "ZCALLRECORD";
const WANTED: [&str; 9] = [
    "ZDATE",
    "ZDURATION",
    "ZADDRESS",
    "ZORIGINATED",
    "ZANSWERED",
    "ZCALLTYPE",
    "ZISO_COUNTRY_CODE",
    "ZLOCATION",
    "ZUNIQUE_ID",
];
const FACETIME_VIDEO: i64 = 8;
/// A year in seconds. A larger number is damage, not a longer call.
const LONGEST: f64 = 366.0 * 86_400.0;

/// Android's numbers for the direction of a call.
const INCOMING: i64 = 1;
const OUTGOING: i64 = 2;
const MISSED: i64 = 3;
/// Android's numbers for whether a call has a number to show.
const SHOWN: i64 = 1;
const UNKNOWN: i64 = 3;

/// Calls that do not go to the phone, by the reason.
#[derive(Default)]
struct LeftOut {
    by_mail: u64,
    without_date: u64,
}

/// Each call with its time, the oldest first, and how many are left out.
fn all(b: &IphoneBackup) -> Result<(Vec<(i64, Value)>, LeftOut)> {
    let (mut seen, mut calls, mut out) = (HashSet::new(), Vec::new(), LeftOut::default());
    let mut each = |r: &db::Row| {
        read(r, &mut seen, &mut calls, &mut out);
        Ok(())
    };
    let history = database(b, "the calls", HISTORY)?;
    history.each_of_main(CALLS, &WANTED, &mut each)?;
    if let Some(recent) = b.database("the newest calls", HOME, RECENT)? {
        recent.each(CALLS, &WANTED, &mut each)?;
    }
    calls.sort_by_key(|(date, _)| *date);
    Ok((calls, out))
}

/// How many `copy` will write.
pub fn count(b: &IphoneBackup) -> Result<u64> {
    Ok(all(b)?.0.len() as u64)
}

pub fn copy(b: &IphoneBackup, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let (calls, out) = all(b)?;
    let mut files = TextFiles::new("calls", "jsonl");
    let mut copied = Copied::default();
    for (_, call) in calls {
        files.push(w, &format!("{call}\n"))?;
        copied.count += 1;
        count(copied.count);
    }
    files.finish(w)?;
    copied.warnings.extend(left_out(
        out.by_mail,
        ["FaceTime call", "FaceTime calls"],
        "with an e-mail address instead of a number (Android's call history has only numbers)",
    ));
    let without = left_out(out.without_date, ["call", "calls"], "without a date");
    copied.warnings.extend(without);
    Ok(copied)
}

fn read(r: &db::Row, seen: &mut HashSet<String>, calls: &mut Vec<(i64, Value)>, out: &mut LeftOut) {
    let id = r.text("ZUNIQUE_ID");
    if !id.is_empty() && !seen.insert(id) {
        return;
    }
    let Some(date) = r.real("ZDATE").filter(|at| unix(*at).is_some()) else {
        out.without_date += 1;
        return;
    };
    let number = r.text("ZADDRESS");
    if number.contains('@') {
        out.by_mail += 1;
        return;
    }
    let is = |column: &str| r.int(column) == Some(1);
    let of_type = match (is("ZORIGINATED"), is("ZANSWERED")) {
        (true, _) => OUTGOING,
        (false, true) => INCOMING,
        (false, false) => MISSED,
    };
    let date = ((date + APPLE_EPOCH as f64) * 1000.0).round() as i64;
    let shown = if number.is_empty() { UNKNOWN } else { SHOWN };
    // Always cut the same way: a second restore knows a call by it.
    let duration = r.real("ZDURATION").filter(|s| (0.0..LONGEST).contains(s));
    let duration = duration.unwrap_or(0.0) as i64;
    let mut call = json!({
        "number": number,
        "date": date,
        "duration": duration,
        "type": of_type,
        "features": i64::from(r.int("ZCALLTYPE") == Some(FACETIME_VIDEO)),
        "presentation": shown,
        "is_read": 1,
    });
    let country = r.text("ZISO_COUNTRY_CODE").to_uppercase();
    for (column, text) in [
        ("countryiso", country),
        ("geocoded_location", r.text("ZLOCATION")),
    ] {
        if !text.is_empty() {
            call[column] = text.into();
        }
    }
    calls.push((date, call));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::from_iphone::tests::written;
    use crate::iphone::test_backup::TestBackup;
    use crate::model::category::CategoryId;

    const TABLE: &str = "CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, ZANSWERED INTEGER, ZCALLTYPE INTEGER, ZORIGINATED INTEGER, ZDATE TIMESTAMP, ZDURATION FLOAT, ZISO_COUNTRY_CODE VARCHAR, ZLOCATION VARCHAR, ZUNIQUE_ID VARCHAR, ZADDRESS BLOB);";

    #[test]
    fn calls_as_android_keeps_them() {
        let main = format!(
            "{TABLE} INSERT INTO ZCALLRECORD VALUES
            (1, 1, 1, 0, 800000000.25, 61.9, 'de', 'Berlin', 'a', '+491701234567'),
            (2, 0, 1, 1, 700000000, 0, 'de', NULL, 'b', CAST('030 1234' AS BLOB)),
            (3, 0, 8, 0, 800000001, 0, NULL, NULL, 'c', '+491701234567'),
            (4, 1, 16, 0, 800000002, 5, NULL, NULL, 'd', 'ada@example.com'),
            (5, 0, 1, 0, 800000003, 0, NULL, NULL, 'e', NULL);"
        );
        let recent = format!(
            "{TABLE} INSERT INTO ZCALLRECORD VALUES
            (1, 0, 8, 0, 800000001, 0, NULL, NULL, 'c', '+491701234567'),
            (2, 1, 1, 0, 800000009, 3, NULL, NULL, 'f', '110');"
        );
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, HISTORY, &main)
            .database(HOME, RECENT, &recent)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, files) = written(CategoryId::Calls, &b, "UTC");
        let said = count(&b).unwrap();
        assert_eq!(said, copied.count, "what is said before is what comes");
        assert_eq!(copied.count, 5);
        assert!(copied.warnings[0].starts_with("left out: 1 FaceTime call with an e-mail"));
        let text = String::from_utf8(files[0].1.clone()).unwrap();
        let calls: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let short = |c: &Value| {
            format!(
                "{} {} {} {}",
                c["type"], c["duration"], c["features"], c["number"]
            )
        };
        let all: Vec<String> = calls.iter().map(short).collect();
        assert_eq!(
            all,
            [
                "2 0 0 \"030 1234\"",
                "1 61 0 \"+491701234567\"",
                "3 0 1 \"+491701234567\"",
                "3 0 0 \"\"",
                "1 3 0 \"110\""
            ]
        );
        assert_eq!(calls[1]["date"], 1_778_307_200_250_i64);
        assert_eq!(
            (&calls[1]["countryiso"], &calls[1]["geocoded_location"]),
            (&"DE".into(), &"Berlin".into())
        );
        assert_eq!(
            (&calls[3]["presentation"], calls[3].get("countryiso")),
            (&3.into(), None)
        );
    }

    /// Times that no calendar can show, and a call that lasts longer than anybody's.
    #[test]
    fn absurd_numbers_are_no_date_and_no_duration() {
        let main = format!(
            "{TABLE} INSERT INTO ZCALLRECORD VALUES
            (1, 1, 1, 0, 1e300, 61, 'de', NULL, 'a', '110'),
            (2, 1, 1, 0, -1e300, 61, 'de', NULL, 'b', '110'),
            (3, 1, 1, 0, 1e15, 61, 'de', NULL, 'c', '110'),
            (4, 1, 1, 0, 800000000, 1e300, 'de', NULL, 'd', '110');"
        );
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, HISTORY, &main)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, files) = written(CategoryId::Calls, &b, "UTC");
        assert_eq!(copied.count, 1);
        assert_eq!(copied.warnings, ["left out: 3 calls without a date"]);
        let call: Value = serde_json::from_slice(&files[0].1).unwrap();
        assert_eq!(call["duration"], 0);
    }

    #[test]
    fn a_call_without_a_date_is_counted() {
        let main = format!(
            "{TABLE} INSERT INTO ZCALLRECORD VALUES
            (1, 1, 1, 0, NULL, 61, 'de', NULL, 'a', '+491701234567'),
            (2, 1, 1, 0, 800000000, 61, 'de', NULL, 'b', '+491701234567'),
            (3, 0, 8, 0, NULL, 0, NULL, NULL, 'c', 'ada@example.com');"
        );
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, HISTORY, &main)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, _) = written(CategoryId::Calls, &b, "UTC");
        assert_eq!(copied.count, 1);
        assert_eq!(copied.warnings, ["left out: 2 calls without a date"]);
    }
}
