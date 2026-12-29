//! Calendars as iCalendar files. phonehop reads only files that it wrote. Times stay as text
//! with the name of their zone: only the phone has the rules of time zones.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use crate::category::phone_data::vcard::{Property, escape, fold, properties};
use crate::category::phone_data::{Row, text};
use crate::checksum::sha256;
use crate::{Error, Result};

pub const CANCELLED: i64 = 2;

/// Columns that are plain text in both.
const TEXTS: [(&str, &str); 3] = [
    ("SUMMARY", "title"),
    ("DESCRIPTION", "description"),
    ("LOCATION", "eventLocation"),
];
/// Columns whose values both write the same way.
const RULES: [(&str, &str); 2] = [("RRULE", "rrule"), ("EXRULE", "exrule")];
const DATES: [(&str, &str); 2] = [("RDATE", "rdate"), ("EXDATE", "exdate")];
type Words = &'static [(i64, &'static str)];
/// Android's numbers for iCalendar's words. What is not here is Android's default.
const WORDS: [(&str, &str, Words); 3] = [
    (
        "STATUS",
        "eventStatus",
        &[(0, "TENTATIVE"), (1, "CONFIRMED"), (CANCELLED, "CANCELLED")],
    ),
    ("TRANSP", "availability", &[(1, "TRANSPARENT")]),
    (
        "CLASS",
        "accessLevel",
        &[(1, "CONFIDENTIAL"), (2, "PRIVATE"), (3, "PUBLIC")],
    ),
];

/// A zone such as `GMT+01:00` has the sign that ends a parameter.
fn in_zone(property: &str, tz: &str) -> String {
    let quote = if tz.contains(':') { "\"" } else { "" };
    format!("{property};TZID={quote}{tz}{quote}")
}

/// `start` with a moment of the helper: `DTSTART;TZID=Europe/Berlin` and `20260316T090000`.
fn moment(out: &mut String, property: &str, m: &Value) {
    let value = m["text"].as_str().unwrap_or_default();
    match m["tz"].as_str() {
        Some(tz) => fold(out, &in_zone(property, tz), value),
        None if value.contains('T') => fold(out, property, value),
        None => fold(out, &format!("{property};VALUE=DATE"), value),
    }
}

fn read_moment(p: &Property) -> Value {
    match p.param("TZID") {
        Some(tz) => json!({"text": p.value, "tz": tz}),
        None => json!({"text": p.value}),
    }
}

/// Android's list of dates is `zone;date,date`, or `date,date` in UTC; several lists are lines.
fn dates(out: &mut String, property: &str, lists: &str) {
    for list in lists.lines().filter(|l| !l.is_empty()) {
        match list.split_once(';') {
            Some((tz, dates)) => fold(out, &in_zone(property, tz), dates),
            None if list.contains('T') => fold(out, property, list),
            None => fold(out, &format!("{property};VALUE=DATE"), list),
        }
    }
}

/// How long an event is. Empty: it has an end, or nobody knows. Android wants a duration for a
/// repeated event, and an end for every other one.
fn duration(e: &Row) -> String {
    let repeated = !text(e, "rrule").is_empty() || !text(e, "rdate").is_empty();
    if !repeated && e.contains_key("end") {
        return String::new();
    }
    let raw = text(e, "duration");
    if let (true, Some(from), Some(to)) = (raw.is_empty(), number(e, "dtstart"), number(e, "dtend"))
    {
        let seconds = (to - from).max(0) / 1000;
        return match number(e, "allDay") {
            Some(1) => format!("P{}D", seconds / 86_400),
            _ => format!("PT{seconds}S"),
        };
    }
    // Android also writes `P3600S`, which is no duration for anybody else.
    let seconds = raw.strip_prefix('P').and_then(|r| r.strip_suffix('S'));
    match seconds.filter(|s| s.bytes().all(|b| b.is_ascii_digit())) {
        Some(s) => format!("PT{s}S"),
        None => raw,
    }
}

fn number(row: &Row, column: &str) -> Option<i64> {
    row.get(column).and_then(Value::as_i64)
}

/// The UIDs of one calendar. No two events have the same: the exceptions of one would count for
/// the other.
struct Uids<'a> {
    calendar: &'a str,
    used: HashMap<String, u32>,
}

impl Uids<'_> {
    /// The event's own, or one made from what it is, so that every backup makes the same.
    fn of(&mut self, e: &Row) -> String {
        let mut uid = text(e, "uid2445");
        if uid.is_empty() {
            let start = e.get("start").map(Value::to_string).unwrap_or_default();
            let (title, rule) = (text(e, "title"), text(e, "rrule"));
            let what = format!("{}\n{title}\n{start}\n{rule}", self.calendar);
            uid = format!("{}@phonehop", &sha256(what.as_bytes())[..32]);
        }
        let n = self.used.entry(uid.clone()).or_default();
        *n += 1;
        if *n == 1 { uid } else { format!("{uid}-{n}") }
    }
}

/// One calendar. `zones`: the `VTIMEZONE`s that its events name; `now`: as `20261225T120000Z`.
pub fn write(calendar: &Value, zones: &[String], events: &[Value], now: &str) -> String {
    let empty = Row::new();
    let c = calendar.as_object().unwrap_or(&empty);
    let name = text(c, "calendar_displayName");
    let mut out = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//phonehop//EN\r\n");
    fold(&mut out, "X-WR-CALNAME", &escape(&name));
    if let Some(color) = number(c, "calendar_color") {
        fold(
            &mut out,
            "X-APPLE-CALENDAR-COLOR",
            &format!("#{:06X}", color & 0xFF_FFFF),
        );
    }
    let zone = text(c, "calendar_timezone");
    if !zone.is_empty() {
        fold(&mut out, "X-WR-TIMEZONE", &zone);
    }
    fold(
        &mut out,
        "X-PHONEHOP-ACCOUNT",
        &escape(&text(c, "account_type")),
    );
    zones.iter().for_each(|z| out.push_str(z.trim_start()));

    let events = events.iter().filter_map(Value::as_object);
    let (exceptions, whole): (Vec<&Row>, Vec<&Row>) =
        events.partition(|e| e.contains_key("instance"));
    let mut of: BTreeMap<Option<i64>, Vec<&Row>> = BTreeMap::new();
    for x in exceptions {
        of.entry(number(x, "original_id")).or_default().push(x);
    }
    let is_cancelled = |x: &&Row| number(x, "eventStatus") == Some(CANCELLED);
    let mut uids = Uids {
        calendar: &name,
        used: HashMap::new(),
    };
    for e in whole {
        let uid = uids.of(e);
        let its = of.remove(&number(e, "_id")).unwrap_or_default();
        let (cancelled, moved): (Vec<&Row>, Vec<&Row>) = its.into_iter().partition(is_cancelled);
        event(&mut out, e, &uid, now, &cancelled);
        moved
            .iter()
            .for_each(|m| event(&mut out, m, &uid, now, &[]));
    }
    // The repeated event itself is gone: what is left of it is an event of its own.
    for x in of.into_values().flatten().filter(|x| !is_cancelled(x)) {
        let mut alone = x.clone();
        alone.remove("instance");
        event(&mut out, &alone, &uids.of(&alone), now, &[]);
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}

fn event(out: &mut String, e: &Row, uid: &str, now: &str, cancelled: &[&Row]) {
    out.push_str("BEGIN:VEVENT\r\n");
    fold(out, "UID", &escape(uid));
    fold(out, "DTSTAMP", now);
    let duration = duration(e);
    for (property, column) in [
        ("DTSTART", "start"),
        ("DTEND", "end"),
        ("RECURRENCE-ID", "instance"),
    ] {
        if let Some(m) = e
            .get(column)
            .filter(|_| column != "end" || duration.is_empty())
        {
            moment(out, property, m);
        }
    }
    if !duration.is_empty() {
        fold(out, "DURATION", &duration);
    }
    for (property, column) in TEXTS {
        let value = text(e, column);
        if !value.is_empty() {
            fold(out, property, &escape(&value));
        }
    }
    for (property, column) in RULES {
        for rule in text(e, column).lines().filter(|r| !r.is_empty()) {
            fold(out, property, rule);
        }
    }
    DATES
        .iter()
        .for_each(|(property, column)| dates(out, property, &text(e, column)));
    for x in cancelled {
        moment(out, "EXDATE", &x["instance"]);
    }
    for (property, column, words) in WORDS {
        let word = words.iter().find(|(n, _)| Some(*n) == number(e, column));
        if let Some((_, word)) = word {
            fold(out, property, word);
        }
    }
    let list = |name: &str| {
        e.get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for guest in list("guests") {
        let of = |k: &str| {
            let raw = guest[k].as_str().unwrap_or_default().replace('"', "'");
            raw.replace(char::is_control, " ")
        };
        fold(
            out,
            &format!("ATTENDEE;CN=\"{}\"", of("name")),
            &format!("mailto:{}", of("email")),
        );
    }
    for minutes in list("reminders").iter().filter_map(Value::as_u64) {
        out.push_str("BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\n");
        fold(out, "TRIGGER", &format!("-PT{minutes}M"));
        out.push_str("END:VALARM\r\n");
    }
    out.push_str("END:VEVENT\r\n");
}

/// A calendar from a backup. Its events are as the helper takes them: an exception comes after
/// its event.
#[derive(Debug, Default)]
pub struct Calendar {
    pub account: String,
    pub name: String,
    /// What the helper needs to make it.
    pub columns: Row,
    pub events: Vec<Value>,
}

pub fn read(file: &str) -> Result<Calendar> {
    let damaged = || Error::Format("a calendar in the backup is damaged".into());
    let mut c = Calendar::default();
    let mut open: Option<Vec<Property>> = None;
    let mut ended = false;
    for p in properties(file) {
        match (p.name.as_str(), p.value.as_str()) {
            ("BEGIN", "VEVENT") if open.is_none() => open = Some(Vec::new()),
            ("BEGIN", "VEVENT") => return Err(damaged()),
            ("END", "VEVENT") => {
                let lines = open.take().ok_or_else(damaged)?;
                c.events.push(read_event(&lines));
            }
            ("END", "VCALENDAR") => ended = true,
            _ => match (&mut open, p.name.as_str()) {
                (Some(lines), _) => lines.push(p),
                (None, "X-WR-CALNAME") => c.name = p.text(),
                (None, "X-PHONEHOP-ACCOUNT") => c.account = p.text(),
                (None, "X-WR-TIMEZONE") => {
                    c.columns.insert("calendar_timezone".into(), p.value.into());
                }
                (None, "X-APPLE-CALENDAR-COLOR") => {
                    let color = i64::from_str_radix(p.value.trim_start_matches('#'), 16);
                    // Android's colours are signed numbers, with full opacity first.
                    let color = i64::from((0xFF00_0000 | color.unwrap_or(0) as u32) as i32);
                    c.columns.insert("calendar_color".into(), color.into());
                }
                _ => {}
            },
        }
    }
    if !ended || open.is_some() {
        return Err(damaged());
    }
    c.columns
        .insert("calendar_displayName".into(), c.name.clone().into());
    Ok(c)
}

/// The length of an iCalendar duration, such as `P1DT2H`, or `-PT5M`: 0.
fn seconds(duration: &str) -> Option<u64> {
    if duration.starts_with('-') {
        return Some(0);
    }
    let (mut all, mut digits) = (0, String::new());
    for c in duration.trim_start_matches('+').strip_prefix('P')?.chars() {
        let unit = match c {
            '0'..='9' => {
                digits.push(c);
                continue;
            }
            'T' if digits.is_empty() => continue,
            'W' => 604_800,
            'D' => 86_400,
            'H' => 3600,
            'M' => 60,
            'S' => 1,
            _ => return None,
        };
        let n: u32 = std::mem::take(&mut digits).parse().ok()?;
        all += u64::from(n) * unit;
    }
    digits.is_empty().then_some(all)
}

fn read_event(lines: &[Property]) -> Value {
    let mut e = json!({"reminders": []});
    let mut columns = Row::new();
    let mut reminders = Vec::new();
    // By zone: Android reads one list with all its dates, and not always a second one.
    let mut lists: [Vec<(String, String)>; 2] = Default::default();
    let mut in_alarm = false;
    for p in lines {
        let name = p.name.as_str();
        match name {
            "BEGIN" => in_alarm = true,
            "END" => in_alarm = false,
            "TRIGGER" => {
                let minutes = p
                    .value
                    .strip_prefix("-PT")
                    .and_then(|m| m.strip_suffix('M'));
                reminders.extend(minutes.and_then(|m| m.parse::<u32>().ok()));
            }
            _ if in_alarm => {}
            "UID" => e["uid"] = p.text().into(),
            "DTSTART" => e["start"] = read_moment(p),
            "DTEND" => e["end"] = read_moment(p),
            "RECURRENCE-ID" => e["instance"] = read_moment(p),
            "DURATION" => drop(columns.insert("duration".into(), p.value.clone().into())),
            _ => {
                if let Some((_, column)) = TEXTS.iter().find(|(n, _)| *n == name) {
                    columns.insert((*column).into(), p.text().into());
                }
                if let Some((_, column)) = RULES.iter().find(|(n, _)| *n == name) {
                    let before = text(&columns, column);
                    let all = if before.is_empty() {
                        p.value.clone()
                    } else {
                        format!("{before}\n{}", p.value)
                    };
                    columns.insert((*column).into(), all.into());
                }
                if let Some(i) = DATES.iter().position(|(n, _)| *n == name) {
                    let zone = p
                        .param("TZID")
                        .map(|tz| format!("{tz};"))
                        .unwrap_or_default();
                    match lists[i].iter_mut().find(|(z, _)| *z == zone) {
                        Some((_, dates)) => dates.extend([",", &p.value]),
                        None => lists[i].push((zone, p.value.clone())),
                    }
                }
                if let Some((_, column, words)) = WORDS.iter().find(|(n, ..)| *n == name) {
                    if let Some((n, _)) = words.iter().find(|(_, w)| *w == p.value) {
                        columns.insert((*column).into(), (*n).into());
                    }
                }
            }
        }
    }
    for ((_, column), list) in DATES.iter().zip(lists).filter(|(_, l)| !l.is_empty()) {
        let lines: Vec<String> = list
            .iter()
            .map(|(zone, dates)| format!("{zone}{dates}"))
            .collect();
        columns.insert((*column).into(), lines.join("\n").into());
    }
    let repeated = columns.contains_key("rrule") || columns.contains_key("rdate");
    if !repeated {
        let length = columns
            .remove("duration")
            .filter(|_| e.get("end").is_none());
        if let Some(n) = length.as_ref().and_then(Value::as_str).and_then(seconds) {
            e["seconds"] = n.into(); // the helper makes an end from it
        }
    }
    e["columns"] = columns.into();
    e["reminders"] = reminders.into();
    e
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    const BERLIN: &str = "Europe/Berlin";

    pub fn at(text: &str) -> Value {
        json!({"text": text, "tz": BERLIN})
    }

    pub fn calendar(kind: &str) -> Value {
        json!({"_id": 1, "account_type": kind, "calendar_displayName": "Home, sweet", "calendar_color": -16744448, "calendar_timezone": BERLIN})
    }

    pub fn events() -> Vec<Value> {
        vec![
            // An exception can come before its event: the helper sorts by start.
            json!({"_id": 3, "original_id": 1, "title": "Weekly, moved", "start": at("20260302T140000"), "end": at("20260302T150000"), "instance": at("20260330T090000"), "reminders": [], "guests": []}),
            json!({"_id": 1, "uid2445": "w@x", "title": "Weekly", "start": at("20260316T090000"), "duration": "P3600S", "rrule": "FREQ=WEEKLY;COUNT=5", "exdate": "Europe/Berlin;20260406T090000", "eventStatus": 1, "availability": 1, "accessLevel": 2, "reminders": [15, 1440], "guests": [{"name": "Bob: B", "email": "bob@example.com"}]}),
            json!({"_id": 4, "original_id": 1, "eventStatus": 2, "start": at("20260323T090000"), "instance": at("20260323T090000"), "reminders": [], "guests": []}),
            json!({"_id": 2, "title": "All day", "description": "a, b; c\nd", "eventLocation": "Köln", "start": {"text": "20260501"}, "end": {"text": "20260502"}, "reminders": [], "guests": []}),
            json!({"_id": 5, "title": "In UTC", "start": {"text": "20260601T100000Z"}, "end": {"text": "20260601T110000Z"}, "reminders": [], "guests": []}),
        ]
    }

    #[test]
    fn the_file_is_icalendar() {
        let zones = ["BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nEND:VTIMEZONE\r\n".to_string()];
        let file = write(&calendar("LOCAL"), &zones, &events(), "20261225T120000Z");
        let whole = file.replace("\r\n ", "");
        for line in [
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "X-WR-CALNAME:Home\\, sweet",
            "X-APPLE-CALENDAR-COLOR:#008000",
            "TZID:Europe/Berlin",
            "UID:w@x",
            "DTSTART;TZID=Europe/Berlin:20260316T090000",
            "DURATION:PT3600S",
            "RRULE:FREQ=WEEKLY;COUNT=5",
            "EXDATE;TZID=Europe/Berlin:20260406T090000",
            "EXDATE;TZID=Europe/Berlin:20260323T090000",
            "RECURRENCE-ID;TZID=Europe/Berlin:20260330T090000",
            "TRANSP:TRANSPARENT",
            "CLASS:PRIVATE",
            "TRIGGER:-PT15M",
            "ATTENDEE;CN=\"Bob: B\":mailto:bob@example.com",
            "DTSTART;VALUE=DATE:20260501",
            "DESCRIPTION:a\\, b\\; c\\nd",
            "DTSTART:20260601T100000Z",
            "END:VCALENDAR",
        ] {
            assert!(whole.contains(&format!("{line}\r\n")), "{line}\n{whole}");
        }
        assert_eq!(
            whole.matches("BEGIN:VEVENT").count(),
            4,
            "a cancelled date is no event"
        );
        assert!(file.split("\r\n").all(|l| l.len() <= 75));
    }

    #[test]
    fn events_survive_their_file() {
        let c = read(&write(&calendar("LOCAL"), &[], &events(), "x")).unwrap();
        assert_eq!(
            (c.account.as_str(), c.name.as_str()),
            ("LOCAL", "Home, sweet")
        );
        assert_eq!(c.columns["calendar_color"], -16744448);
        let title = |e: &Value| e["columns"]["title"].as_str().unwrap().to_string();
        let titles: Vec<String> = c.events.iter().map(title).collect();
        assert_eq!(
            titles,
            ["Weekly", "Weekly, moved", "All day", "In UTC"],
            "an exception after its event"
        );
        let weekly = &c.events[0];
        assert_eq!(
            (&weekly["uid"], &weekly["start"]),
            (&json!("w@x"), &at("20260316T090000"))
        );
        assert_eq!(weekly["reminders"], json!([15, 1440]));
        assert_eq!(
            weekly["columns"]["exdate"],
            "Europe/Berlin;20260406T090000,20260323T090000"
        );
        assert_eq!(weekly["columns"]["duration"], "PT3600S");
        assert!(weekly.get("end").is_none(), "Android wants one of the two");
        assert!(
            weekly["columns"].get("guests").is_none(),
            "nobody gets an invitation"
        );
        let moved = &c.events[1];
        assert_eq!(
            (&moved["uid"], &moved["instance"]),
            (&json!("w@x"), &at("20260330T090000"))
        );
        assert_eq!(c.events[2]["columns"]["description"], "a, b; c\nd");
        assert_eq!(c.events[2]["start"], json!({"text": "20260501"}));
    }

    /// Local events often have no UID. The same event needs the same one in every backup, or a
    /// restore of the second would bring it again.
    #[test]
    fn an_event_without_a_uid_gets_one_that_stays() {
        let uid = |e: &[Value]| {
            read(&write(&calendar("LOCAL"), &[], e, "x"))
                .unwrap()
                .events[2]["uid"]
                .clone()
        };
        let mut again = events();
        again[3]["_id"] = json!(99);
        assert_eq!(uid(&events()), uid(&again));
        assert!(uid(&again).as_str().unwrap().ends_with("@phonehop"));
    }

    /// The events of a file with only these.
    fn there_and_back(events: &[Value]) -> Vec<Value> {
        read(&write(&calendar("LOCAL"), &[], events, "x"))
            .unwrap()
            .events
    }

    /// Android takes the end of a repeated event only as a duration.
    #[test]
    fn a_repeated_event_with_an_end_gets_a_duration() {
        let hour = json!({"_id": 1, "title": "a", "rrule": "FREQ=DAILY", "dtstart": 0, "dtend": 3_600_000, "start": at("20260316T090000"), "end": at("20260316T100000")});
        let days = json!({"_id": 2, "title": "b", "rrule": "FREQ=YEARLY", "dtstart": 0, "dtend": 172_800_000, "allDay": 1, "start": {"text": "20260501"}, "end": {"text": "20260503"}});
        let back = there_and_back(&[hour, days]);
        let durations: Vec<&Value> = back.iter().map(|e| &e["columns"]["duration"]).collect();
        assert_eq!(durations, ["PT3600S", "P2D"]);
        assert!(back.iter().all(|e| e.get("end").is_none()));
    }

    /// And the end of every other event only as an end. Some apps write a duration instead.
    #[test]
    fn a_single_event_with_a_duration_gets_its_length() {
        let lasting = |duration: &str| {
            let e = json!({"_id": 1, "title": "a", "duration": duration, "start": at("20260316T090000")});
            let back = there_and_back(&[e]).remove(0);
            assert!(back["columns"].get("duration").is_none(), "{back}");
            back["seconds"].clone()
        };
        assert_eq!(lasting("PT1H30M"), 5400);
        assert_eq!(lasting("P3600S"), 3600);
        assert_eq!(lasting("P1DT2H3M4S"), 93_784);
        assert_eq!(lasting("P2W"), 1_209_600);
        assert_eq!(
            lasting("-PT5M"),
            0,
            "an event does not end before it starts"
        );
        assert_eq!(lasting("soon"), Value::Null);
        assert!(
            there_and_back(&events())
                .iter()
                .all(|e| e.get("seconds").is_none())
        );
    }

    /// Two events must not share a UID: the exceptions of one would count for the other.
    #[test]
    fn no_two_events_have_the_same_uid() {
        let event = |id: u64, uid: &str| json!({"_id": id, "uid2445": uid, "title": "a", "rrule": "FREQ=DAILY", "start": at("20260316T090000")});
        let moved = |of: u64| json!({"_id": of + 10, "original_id": of, "title": "a", "start": at("20260317T100000"), "instance": at("20260317T090000")});
        let uids = |own: &str| -> Vec<String> {
            let back = there_and_back(&[event(1, own), event(2, own), moved(1), moved(2)]);
            back.iter()
                .map(|e| e["uid"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(uids("a@x"), ["a@x", "a@x", "a@x-2", "a@x-2"]);
        let made = uids("");
        assert!(
            made[0] == made[1] && made[2] == made[3] && made[0] != made[2],
            "{made:?}"
        );
    }

    /// A zone without a name, such as `GMT+01:00`, has the sign that ends a parameter.
    #[test]
    fn odd_zones_words_and_names_survive() {
        let zone = |text: &str| json!({"text": text, "tz": "GMT+01:00"});
        let odd = json!({
            "_id": 1, "uid2445": "a,b;c", "title": "called off", "eventStatus": 2,
            "rrule": "FREQ=DAILY;COUNT=9", "rdate": "20260601T100000Z", "duration": "P1D",
            "exdate": "GMT+01:00;20260317T090000\n20260318T080000Z\nGMT+01:00;20260319T090000",
            "start": zone("20260316T090000"),
            "guests": [{"name": "two\nlines", "email": "a@example.com"}],
        });
        let file = write(&calendar("LOCAL"), &[], std::slice::from_ref(&odd), "x");
        assert!(!file.replace("\r\n", "").contains('\n'), "{file}");
        let e = there_and_back(&[odd]).remove(0);
        assert_eq!(e["uid"], "a,b;c");
        assert_eq!(e["start"], zone("20260316T090000"));
        assert_eq!(
            e["columns"]["eventStatus"], 2,
            "not an event again that was called off"
        );
        assert_eq!(e["columns"]["rdate"], "20260601T100000Z");
        assert_eq!(e["columns"]["duration"], "P1D");
        let dates = "GMT+01:00;20260317T090000,20260319T090000\n20260318T080000Z";
        assert_eq!(e["columns"]["exdate"], dates);
    }

    #[test]
    fn a_damaged_calendar_is_an_error() {
        let whole = write(&calendar("LOCAL"), &[], &events(), "x");
        for cut in [
            whole.replace("END:VCALENDAR\r\n", ""),
            whole.replacen("END:VEVENT\r\n", "", 1),
            whole.replacen("BEGIN:VEVENT\r\n", "", 1),
            write(&calendar("LOCAL"), &[], &events()[3..4], "x").replace("END:VEVENT\r\n", ""),
            String::new(),
        ] {
            assert!(read(&cut).is_err(), "{cut}");
        }
    }
}
