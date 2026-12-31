//! The call history. Android 12 or newer.

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::helper::Helper;
use crate::category::phone_data::text_files::{TextFiles, each_file, is_ours, read_text};
use crate::category::phone_data::{Copied, Count, Restored, Row, Sims, keep, keys, text};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::PartSeriesWriter;
use crate::model::category::CategoryId;
use crate::model::source::Source;

const COLUMNS: &[&str] = &[
    "number",
    "post_dial_digits",
    "via_number",
    "date",
    "duration",
    "type",
    "features",
    "presentation",
    "countryiso",
    "geocoded_location",
    "new",
    "is_read",
    "subject",
    "priority",
    "location",
    "missed_reason",
    "block_reason",
    "subscription_id",
    "subscription_component_name",
];
/// They name a SIM of the old phone.
const OF_THE_SIM: [&str; 2] = ["subscription_id", "subscription_component_name"];
/// Android keeps so many calls of a SIM.
const KEPT_BY_ANDROID: u64 = 500;

/// What a call is known by, beside its number.
fn key(row: &Row) -> String {
    ["date", "type", "duration"].map(|c| text(row, c)).join("|")
}

fn who(row: &Row) -> Vec<String> {
    vec![text(row, "number")]
}

pub fn backup(helper: &Helper, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let mut files = TextFiles::new("calls", "jsonl");
    let (mut copied, mut sims) = (Copied::default(), Sims::default());
    helper.export(CategoryId::Calls, true, |lines| {
        while let Some(line) = lines.line()? {
            if sims.take(&line) {
                continue;
            }
            files.push(
                w,
                &format!("{}\n", Value::Object(keep(&line["row"], COLUMNS))),
            )?;
            copied.count += 1;
            count(copied.count);
        }
        Ok(())
    })?;
    files.finish(w)?;
    if copied.count > 0 {
        sims.write(w)?;
    }
    Ok(copied)
}

pub fn restore(helper: &Helper, series: &SeriesReader, count: &mut Count) -> Result<Restored> {
    let mut there = keys::Entries::default();
    helper.export(CategoryId::Calls, false, |lines| {
        while let Some(line) = lines.line()? {
            if let Some(row) = line["row"].as_object() {
                there.add(&key(row), who(row), ());
            }
        }
        Ok(())
    })?;
    let mut r = Restored::default();
    let (mut seen, mut sent) = (0, 0);
    let answer = helper.import(CategoryId::Calls, |send| {
        each_file(series, |name, file| {
            if !is_ours(name, "calls", "jsonl") {
                return Ok(()); // sims.json
            }
            for line in read_text(file)?.lines() {
                let mut row = keep(&serde_json::from_str(line)?, COLUMNS);
                seen += 1;
                count(seen);
                if there.has(&key(&row), who(&row)) {
                    r.already += 1;
                    continue;
                }
                OF_THE_SIM.iter().for_each(|c| drop(row.remove(*c)));
                row.insert("new".into(), 0.into()); // no alert for an old missed call
                send(&json!({ "row": row }), &[])?;
                sent += 1;
            }
            Ok(())
        })
    })?;
    let mut r = r.answered(sent, answer);
    if r.added > KEPT_BY_ANDROID {
        let kept = match series.source() {
            Source::Backup => "They stay in the backup, if you made one",
            Source::OldPhone => "They stay on the old phone",
        };
        r.notes.push(format!("Android keeps only the last 500 calls of a SIM, so older ones can go away with the next call. {kept}"));
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::category::phone_data::tests;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::format::PartInfo;

    fn back_up(dev: &FakeDevice, dir: &Path) -> (Copied, Vec<PartInfo>) {
        tests::back_up(dev, dir, CategoryId::Calls, |h, w| {
            backup(h, w, &mut |_| {})
        })
    }

    fn put_back(dev: &FakeDevice, dir: &Path, parts: &[PartInfo]) -> Restored {
        tests::put_back(dev, dir, parts, |h, s| restore(h, s, &mut |_| {})).unwrap()
    }

    fn call(number: &str, date: u64, kind: u64) -> Value {
        json!({
            "_id": date, "number": number, "date": date, "duration": 60, "type": kind,
            "new": 1, "is_read": 0, "name": "cached", "subscription_id": "89490200001",
            "geocoded_location": "Köln",
        })
    }

    #[test]
    fn a_call_with_another_area_code_is_another_call() {
        for (there, same) in [("+49 30 5551234", false), ("089 5551234", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let phone = |number: &str| {
                let dev = FakeDevice::android(34);
                dev.set_phone_data(PhoneData {
                    calls: vec![call(number, 1, 1)],
                    ..PhoneData::default()
                });
                dev
            };
            let (_, parts) = back_up(&phone("+49 89 5551234"), tmp.path());
            let new = phone(there);
            let r = put_back(&new, tmp.path(), &parts);
            assert_eq!(r.already == 1, same, "{there}");
            assert_eq!(put_back(&new, tmp.path(), &parts).already, 1, "{there}");
        }
    }

    #[test]
    fn calls_come_back_once_without_what_belongs_to_the_old_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let calls = vec![
            call("+491705551234", 1000, 1),
            call("+491705551234", 2000, 3),
            call("", 3000, 3),
        ];
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            calls,
            sims: vec![
                json!({"_id": 1, "icc_id": "89490200001", "display_name": "SIM 1", "secret": "x"}),
            ],
            ..PhoneData::default()
        });
        let (copied, parts) = back_up(&old, tmp.path());
        assert_eq!(copied.count, 3);
        let sims: Value = SeriesReader::new(tmp.path(), &parts, None)
            .read_json_entry("sims.json")
            .unwrap();
        let sim = json!({"_id": 1, "icc_id": "89490200001", "display_name": "SIM 1"});
        assert_eq!(sims, json!([sim]), "only the columns that phonehop knows");

        let new = FakeDevice::android(34);
        new.set_phone_data(PhoneData {
            calls: vec![call("0170 5551234", 1000, 1)],
            ..PhoneData::default()
        });
        let r = put_back(&new, tmp.path(), &parts);
        assert_eq!((r.added, r.already, r.failed), (2, 1, 0));
        assert_eq!(put_back(&new, tmp.path(), &parts).added, 0);
        let missed = &new.phone_data().calls[1];
        assert_eq!(
            (&missed["type"], &missed["new"]),
            (&json!(3), &json!(0)),
            "no alert for an old call"
        );
        assert_eq!(missed["geocoded_location"], "Köln");
        for gone in ["_id", "name", "subscription_id"] {
            assert!(missed.get(gone).is_none(), "{gone}");
        }
    }

    /// A phone that does not say which SIMs it has is not a phone without one.
    #[test]
    fn unknown_sims_are_told_apart_from_no_sim() {
        let sims_of = |sims: Vec<Value>| -> Option<Value> {
            let tmp = tempfile::tempdir().unwrap();
            let old = FakeDevice::android(34);
            old.set_phone_data(PhoneData {
                calls: vec![call("110", 1, 1)],
                sims,
                ..PhoneData::default()
            });
            let (copied, parts) = back_up(&old, tmp.path());
            assert_eq!(copied.count, 1);
            SeriesReader::new(tmp.path(), &parts, None)
                .read_json_entry("sims.json")
                .ok()
        };
        assert_eq!(sims_of(vec![Value::Null]), Some(Value::Null));
        assert_eq!(sims_of(vec![]), None);
    }

    /// Android keeps the last 500 calls of a SIM, and removes the rest with the next call.
    #[test]
    fn many_calls_get_a_note() {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(34);
        let calls = (0..501).map(|n| call("110", n, 2)).collect();
        old.set_phone_data(PhoneData {
            calls,
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let r = put_back(&FakeDevice::android(34), tmp.path(), &parts);
        let note = "Android keeps only the last 500 calls of a SIM, so older ones can go away with the next call.";
        assert_eq!(
            r.notes,
            [format!("{note} They stay in the backup, if you made one")]
        );
        // In a move they stay on the old phone.
        let r = tests::put_back(&FakeDevice::android(34), tmp.path(), &parts, |h, s| {
            restore(h, &(*s).read_from(Source::OldPhone), &mut |_| {})
        });
        assert_eq!(
            r.unwrap().notes,
            [format!("{note} They stay on the old phone")]
        );
    }
}
