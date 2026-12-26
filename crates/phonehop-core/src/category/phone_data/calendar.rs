//! Calendars: every account's in a backup, only the phone's own in a restore (spec §9).

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::helper::Helper;
use crate::category::phone_data::text_files::{append, each_file, is_ours, read_text};
use crate::category::phone_data::{Copied, Count, Restored, ical, keys, text};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::PartSeriesWriter;
use crate::model::category::CategoryId;
use crate::time::{now_secs, utc_iso};

/// The account of calendars that belong to the phone alone.
pub(super) const LOCAL: &str = "LOCAL";

/// One calendar of the phone: its columns, the time zones, the events.
type OnPhone = (Value, Vec<String>, Vec<Value>);

/// Every calendar, one at a time.
fn each_calendar(helper: &Helper, mut each: impl FnMut(OnPhone) -> Result<()>) -> Result<()> {
    helper.export(CategoryId::Calendar, true, |lines| {
        let mut open: Option<OnPhone> = None;
        while let Some(mut line) = lines.line()? {
            if line.get("calendar").is_some() {
                let next = (line["calendar"].take(), Vec::new(), Vec::new());
                if let Some(whole) = open.replace(next) {
                    each(whole)?;
                }
            } else if let Some((_, zones, events)) = &mut open {
                match line["text"].as_str() {
                    Some(zone) => zones.push(zone.to_string()),
                    None => events.push(line["event"].take()),
                }
            }
        }
        open.map_or(Ok(()), &mut each)
    })
}

pub fn backup(helper: &Helper, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let mut copied = Copied::default();
    let mut files = 0;
    let now = utc_iso(now_secs()).replace(['-', ':'], "");
    each_calendar(helper, |(calendar, zones, events)| {
        let file = ical::write(&calendar, &zones, &events, &now);
        // Without the cancelled dates, which are a line of their event.
        let n = file.matches("\r\nBEGIN:VEVENT\r\n").count() as u64;
        if n == 0 {
            return Ok(());
        }
        files += 1;
        append(w, format!("calendar/{files:04}.ics"), file.as_bytes())?;
        copied.count += n;
        copied.in_accounts += if calendar["account_type"] == LOCAL {
            0
        } else {
            n
        };
        count(copied.count);
        Ok(())
    })?;
    Ok(copied)
}

/// Any of them in common means the same event.
fn keys_of(
    calendar: &str,
    uid: &str,
    title: &str,
    start: &Value,
    instance: Option<&Value>,
) -> [String; 2] {
    let when = |m: &Value| {
        let of = |name: &str| m[name].as_str().unwrap_or_default().to_string();
        format!("{} {}", of("text"), of("tz"))
    };
    let (calendar, title) = (keys::words(calendar), keys::words(title));
    // A changed date of a repeated event can have the start and the title of the whole series.
    let instance = instance.map(when).unwrap_or_default();
    [
        format!("{calendar}|{}|{title}|{instance}", when(start)),
        // Every event of a backup has a UID.
        format!("uid|{uid}|{instance}"),
    ]
}

pub fn restore(helper: &Helper, series: &SeriesReader, count: &mut Count) -> Result<Restored> {
    let mut there: HashSet<String> = HashSet::new();
    each_calendar(helper, |(calendar, _, events)| {
        let name = calendar["calendar_displayName"]
            .as_str()
            .unwrap_or_default();
        for e in events.iter().filter_map(Value::as_object) {
            let start = e.get("start").unwrap_or(&Value::Null);
            there.extend(keys_of(
                name,
                &text(e, "uid2445"),
                &text(e, "title"),
                start,
                e.get("instance"),
            ));
        }
        Ok(())
    })?;
    let mut r = Restored::default();
    let (mut seen, mut sent) = (0, 0);
    let answer = helper.import(CategoryId::Calendar, |send| {
        each_file(series, |name, file| {
            if !is_ours(name, "calendar", "ics") {
                return Ok(());
            }
            let calendar = ical::read(&read_text(file)?)?;
            if calendar.account != LOCAL {
                r.in_accounts += calendar.events.len() as u64;
                seen += calendar.events.len() as u64;
                count(seen);
                return Ok(());
            }
            let mut begun = false;
            for e in &calendar.events {
                seen += 1;
                count(seen);
                let of = |name: &str| e[name].as_str().unwrap_or_default();
                let title = e["columns"]["title"].as_str().unwrap_or_default();
                let keys = keys_of(
                    &calendar.name,
                    of("uid"),
                    title,
                    &e["start"],
                    e.get("instance"),
                );
                if keys.iter().any(|k| there.contains(k)) {
                    r.already += 1;
                    continue;
                }
                if !std::mem::replace(&mut begun, true) {
                    send(&json!({ "calendar": calendar.columns }), &[])?;
                }
                send(&json!({ "event": e }), &[])?;
                sent += 1;
            }
            Ok(())
        })
    })?;
    Ok(r.answered(sent, answer))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::category::phone_data::ical::tests::{at, calendar, events};
    use crate::category::phone_data::tests;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::format::PartInfo;

    fn back_up(dev: &FakeDevice, dir: &Path) -> (Copied, Vec<PartInfo>) {
        tests::back_up(dev, dir, CategoryId::Calendar, |h, w| {
            backup(h, w, &mut |_| {})
        })
    }

    fn put_back(dev: &FakeDevice, dir: &Path, parts: &[PartInfo]) -> Restored {
        tests::put_back(dev, dir, parts, |h, s| restore(h, s, &mut |_| {})).unwrap()
    }

    #[test]
    fn the_phones_own_calendars_come_back_once() {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(34);
        let mut google = calendar("com.google");
        google["calendar_displayName"] = json!("Work");
        old.set_phone_data(PhoneData {
            calendars: vec![
                (calendar("LOCAL"), events()),
                (google, events()[3..].to_vec()),
            ],
            ..PhoneData::default()
        });
        let (copied, parts) = back_up(&old, tmp.path());
        // The cancelled date of the weekly event is in the file, and is not counted as an event.
        assert_eq!((copied.count, copied.in_accounts), (6, 2));

        let new = FakeDevice::android(34);
        let r = put_back(&new, tmp.path(), &parts);
        assert_eq!((r.added, r.already, r.in_accounts, r.failed), (4, 0, 2, 0));
        let r = put_back(&new, tmp.path(), &parts);
        assert_eq!((r.added, r.already), (0, 4));
        let calendars = new.phone_data().calendars;
        assert_eq!(calendars.len(), 1);
        assert_eq!(calendars[0].0["calendar_displayName"], "Home, sweet");
    }

    /// The user's account has synced the same event, or an older phonehop wrote it without its UID.
    #[test]
    fn an_event_is_also_known_by_calendar_start_and_title() {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            calendars: vec![(calendar("LOCAL"), events()[3..].to_vec())],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let new = old; // its rows have no UID
        let r = put_back(&new, tmp.path(), &parts);
        assert_eq!((r.added, r.already), (0, 2));
    }

    /// Only the place of the first date was changed, so it has the start and the title of its
    /// series. An interrupted restore left it out; the next one brings it.
    #[test]
    fn a_changed_first_date_is_not_its_series() {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(34);
        let mut series = events()[1].clone();
        series["exdate"] = Value::Null;
        let mut first = series.clone();
        first["_id"] = json!(2);
        first["original_id"] = series["_id"].clone();
        first["instance"] = series["start"].clone();
        first["end"] = at("20260316T100000");
        first["eventLocation"] = json!("Room 2");
        first["eventStatus"] = json!(1);
        for gone in ["rrule", "duration", "exdate"] {
            first.as_object_mut().unwrap().remove(gone);
        }
        old.set_phone_data(PhoneData {
            calendars: vec![(calendar("LOCAL"), vec![series, first])],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let new = FakeDevice::android(34);
        assert_eq!(put_back(&new, tmp.path(), &parts).added, 2);
        let mut cut = new.phone_data();
        cut.calendars[0].1.truncate(1); // what a lost phone can leave
        new.set_phone_data(cut);
        let r = put_back(&new, tmp.path(), &parts);
        assert_eq!((r.added, r.already), (1, 1));
        let r = put_back(&new, tmp.path(), &parts);
        assert_eq!((r.added, r.already), (0, 2));
    }

    /// What the new phone has, as its own backup says it.
    fn file_of(dev: &FakeDevice) -> ical::Calendar {
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(dev, tmp.path());
        let mut file = None;
        each_file(&SeriesReader::new(tmp.path(), &parts, None), |name, f| {
            assert_eq!(name, "calendar/0001.ics");
            file = Some(ical::read(&read_text(f)?)?);
            Ok(())
        })
        .unwrap();
        file.unwrap()
    }

    /// A second generation says the same as the first, and a second restore adds nothing.
    #[test]
    fn moved_and_cancelled_dates_come_back_once_and_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            calendars: vec![(calendar("LOCAL"), events())],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let new = FakeDevice::android(34);
        assert_eq!(put_back(&new, tmp.path(), &parts).added, 4);
        assert_eq!(put_back(&new, tmp.path(), &parts).added, 0);

        let (before, after) = (file_of(&old), file_of(&new));
        assert_eq!(after.events, before.events);
        let [weekly, moved, ..] = &after.events[..] else {
            panic!("{:?}", after.events)
        };
        assert_eq!(
            (&weekly["uid"], &moved["uid"]),
            (&json!("w@x"), &json!("w@x"))
        );
        assert_eq!(
            moved["instance"],
            at("20260330T090000"),
            "its RECURRENCE-ID"
        );
        let dates = weekly["columns"]["exdate"].as_str().unwrap();
        assert_eq!(
            dates.matches("20260323T090000").count(),
            1,
            "cancelled once: {dates}"
        );
        let on_phone = new.phone_data().calendars[0].1.clone();
        let cancelled = on_phone.iter().filter(|e| e["eventStatus"] == 2).count();
        assert_eq!(
            cancelled, 0,
            "a date of the series, not an event of its own"
        );
    }

    /// A date that was moved after the first restore finds the event that is there already.
    #[test]
    fn a_new_exception_finds_the_event_that_the_phone_has() {
        let tmp = tempfile::tempdir().unwrap();
        let old = FakeDevice::android(34);
        let backup_with = |events: Vec<Value>, name: &str| {
            let calendars = vec![(calendar("LOCAL"), events)];
            old.set_phone_data(PhoneData {
                calendars,
                ..PhoneData::default()
            });
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let parts = back_up(&old, &dir).1;
            (dir, parts)
        };
        let new = FakeDevice::android(34);
        let (dir, parts) = backup_with(vec![events()[1].clone()], "a");
        assert_eq!(put_back(&new, &dir, &parts).added, 1);
        let (dir, parts) = backup_with(events()[..2].to_vec(), "b");
        let r = put_back(&new, &dir, &parts);
        assert_eq!((r.added, r.already, r.failed), (1, 1, 0), "{:?}", r.why);
    }
}
