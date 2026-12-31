//! The calendars of an iPhone.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::converted::{left_out, note};
use crate::category::phone_data::from_iphone::accounts::{Accounts, Told, Whose};
use crate::category::phone_data::from_iphone::database;
use crate::category::phone_data::from_iphone::repeats::{Repeat, rule};
use crate::category::phone_data::ical::CANCELLED;
use crate::category::phone_data::text_files::append;
use crate::category::phone_data::vcard::fold;
use crate::category::phone_data::{Copied, Count, Row, ical, text};
use crate::format::part_writer::PartSeriesWriter;
use crate::iphone::IphoneBackup;
use crate::iphone::database::{self as db, Database};
use crate::plist::unix;
use crate::time::{now_secs, utc_iso};

pub const CALENDARS: &str = "Library/Calendar/Calendar.sqlitedb";

/// Android's account of calendars that belong to the phone alone.
const LOCAL: &str = "LOCAL";
/// A time that is the same on the clock in every zone.
const FLOATING: &str = "_float";
const DAY: i64 = 86_400;
/// Other programs need the changes of the clock up to some year.
const LAST_CHANGE: i64 = 2_145_916_800; // 2038

/// How many calendars with events are copied. An iPhone has a few dozen. Each takes some memory and
/// becomes a file, and a small database can name any number.
const MOST_CALENDARS: usize = 1000;

/// The kinds of `Store.type` that no phone keeps as its own events.
const SUBSCRIBED: i64 = 4;
const BIRTHDAYS: i64 = 5;
const REMINDERS: i64 = 6;

/// The zones of times: only names that this computer knows.
struct Zones {
    known: HashMap<String, Option<TimeZone>>,
    /// For times without a zone.
    here: String,
}

impl Zones {
    fn get(&mut self, name: &str) -> Option<TimeZone> {
        let find = || TimeZone::get(name).ok();
        let zone = self.known.entry(name.to_string()).or_insert_with(find);
        zone.clone()
    }
}

/// Text such as `20260316T090000`, as the clock of a zone showed it.
fn clock(at: i64, zone: &TimeZone) -> Option<String> {
    let at = Timestamp::from_second(at).ok()?;
    let at = at.to_zoned_datetime(zone.clone());
    Some(at.strftime("%Y%m%dT%H%M%S").to_string())
}

fn date(at: i64) -> Option<String> {
    let whole = clock(at, &TimeZone::UTC)?;
    whole.split_once('T').map(|(day, _)| day.to_string())
}

/// In which way the times of one event are written.
#[derive(Clone)]
enum Times {
    WholeDays,
    /// Without a zone on the iPhone: the same on the clock, so its seconds are those of UTC.
    Floating(String),
    Zone(String, TimeZone),
    Utc,
}

impl Times {
    /// A moment as `ical::write` takes it.
    fn moment(&self, at: i64) -> Option<Value> {
        Some(match self {
            Times::WholeDays => json!({"text": date(at)?}),
            Times::Floating(here) => json!({"text": clock(at, &TimeZone::UTC)?, "tz": here}),
            Times::Zone(name, zone) => json!({"text": clock(at, zone)?, "tz": name}),
            Times::Utc => json!({"text": format!("{}Z", clock(at, &TimeZone::UTC)?)}),
        })
    }

    /// The end of a repeated event: a day, or a moment of UTC.
    fn until(&self, at: i64) -> Option<String> {
        match self {
            Times::WholeDays => date(at),
            _ => Some(format!("{}Z", clock(at, &TimeZone::UTC)?)),
        }
    }

    /// Android's list of dates: `Europe/Berlin;20260316T090000,…`.
    fn list(&self, all: &[i64]) -> String {
        let texts = all.iter().filter_map(|at| self.moment(*at));
        let texts: Vec<String> = texts
            .filter_map(|m| m["text"].as_str().map(str::to_string))
            .collect();
        match self {
            _ if texts.is_empty() => String::new(),
            Times::Floating(zone) | Times::Zone(zone, _) => format!("{zone};{}", texts.join(",")),
            _ => texts.join(","),
        }
    }
}

/// The definition of a time zone, for other programs: phonehop itself goes by the name.
fn definition(name: &str, zone: &TimeZone, from: i64) -> Option<String> {
    let start = Timestamp::from_second(from).ok()?;
    let offset = |o: jiff::tz::Offset| {
        let (sign, s) = (if o.seconds() < 0 { '-' } else { '+' }, o.seconds().abs());
        format!("{sign}{:02}{:02}", s / 3600, s % 3600 / 60)
    };
    let mut out = String::from("BEGIN:VTIMEZONE\r\n");
    fold(&mut out, "TZID", name);
    let mut before = zone.to_offset(start);
    // Changes of one kind, such as every start of summer time, are one entry with a list.
    let mut changes: BTreeMap<(String, String, String, bool), Vec<String>> = BTreeMap::new();
    let first = zone.to_offset_info(start);
    let key =
        |from: String, to: String, name: &str, summer: bool| (from, to, name.to_string(), summer);
    let still = offset(before);
    changes.insert(
        key(
            still.clone(),
            still,
            first.abbreviation(),
            first.dst().is_dst(),
        ),
        vec![clock(from, zone)?],
    );
    let following = zone.following(start);
    for t in following.take_while(|t| t.timestamp().as_second() < LAST_CHANGE) {
        // By the clock before the change.
        let at = t.timestamp().as_second() + i64::from(before.seconds());
        let kind = key(
            offset(before),
            offset(t.offset()),
            t.abbreviation(),
            t.dst().is_dst(),
        );
        changes
            .entry(kind)
            .or_default()
            .push(clock(at, &TimeZone::UTC)?);
        before = t.offset();
    }
    for ((from, to, name, summer), at) in changes {
        let kind = if summer { "DAYLIGHT" } else { "STANDARD" };
        out.push_str(&format!("BEGIN:{kind}\r\n"));
        fold(&mut out, "DTSTART", &at[0]);
        if at.len() > 1 {
            fold(&mut out, "RDATE", &at[1..].join(","));
        }
        fold(&mut out, "TZOFFSETFROM", &from);
        fold(&mut out, "TZOFFSETTO", &to);
        fold(&mut out, "TZNAME", &name);
        out.push_str(&format!("END:{kind}\r\n"));
    }
    out.push_str("END:VTIMEZONE\r\n");
    Some(out)
}

const ITEM: [&str; 23] = [
    "summary",
    "location_id",
    "description",
    "start_date",
    "start_tz",
    "end_date",
    "all_day",
    "calendar_id",
    "orig_item_id",
    "orig_date",
    "status",
    "availability",
    "url",
    "conference_url",
    "unique_identifier",
    "hidden",
    "has_recurrences",
    "entity_type",
    "phantom_master",
    "junk_status",
    "UUID",
    "last_modified",
    "calendar_scale",
];
const EVENT: i64 = 2;

/// What belongs to events, by the number of the event.
struct Of {
    places: HashMap<i64, String>,
    repeats: HashMap<i64, (Repeat, Option<f64>)>,
    /// How many rules an event has beside the one in `repeats`.
    more_rules: HashMap<i64, u64>,
    left_out: HashMap<i64, Vec<i64>>,
    reminders: HashMap<i64, Vec<i64>>,
    guests: HashMap<i64, Vec<Value>>,
    /// How many reminders and guests an event has that Android cannot take.
    other_reminders: HashMap<i64, u64>,
    other_guests: HashMap<i64, u64>,
}

impl Of {
    fn read(d: &Database) -> Result<Of> {
        let mut of = Of {
            places: HashMap::new(),
            repeats: HashMap::new(),
            more_rules: HashMap::new(),
            left_out: HashMap::new(),
            reminders: HashMap::new(),
            guests: HashMap::new(),
            other_reminders: HashMap::new(),
            other_guests: HashMap::new(),
        };
        d.each("Location", &["title", "address"], |r| {
            let (title, address) = (r.text("title"), r.text("address"));
            let place = match address.contains(&title) {
                true => address,
                false if address.is_empty() => title,
                false => format!("{title}\n{address}"),
            };
            of.places.insert(r.id, place);
            Ok(())
        })?;
        let wanted = [
            "frequency",
            "interval",
            "week_start",
            "count",
            "end_date",
            "specifier",
            "owner_id",
        ];
        d.each("Recurrence", &wanted, |r| {
            let n = |column: &str| r.int(column).unwrap_or(0);
            let repeat = Repeat {
                frequency: n("frequency"),
                interval: n("interval"),
                count: n("count"),
                until: None,
                week_start: n("week_start"),
                days: r.text("specifier"),
            };
            // Rows come by their number, and Android takes one rule for each event.
            match of.repeats.entry(n("owner_id")) {
                Entry::Vacant(first) => {
                    first.insert((repeat, r.real("end_date")));
                }
                Entry::Occupied(_) => *of.more_rules.entry(n("owner_id")).or_default() += 1,
            }
            Ok(())
        })?;
        d.each("ExceptionDate", &["owner_id", "date"], |r| {
            let date = r.real("date").and_then(unix);
            if let (Some(owner), Some(date)) = (r.int("owner_id"), date) {
                of.left_out.entry(owner).or_default().push(date);
            }
            Ok(())
        })?;
        let wanted = [
            "trigger_date",
            "trigger_interval",
            "calendaritem_owner_id",
            "disabled",
            "orig_alarm_id",
        ];
        d.each("Alarm", &wanted, |r| {
            // Snoozing one makes another one that names it.
            let is_on = ["disabled", "orig_alarm_id"].map(|c| r.int(c).unwrap_or(0)) == [0, 0];
            let (Some(owner), true) = (r.int("calendaritem_owner_id"), is_on) else {
                return Ok(());
            };
            let before = r.int("trigger_interval");
            let before = before.filter(|n| (-366 * DAY..=0).contains(n));
            match (before, r.real("trigger_date")) {
                (Some(before), None) => of.reminders.entry(owner).or_default().push(-before / 60),
                _ => *of.other_reminders.entry(owner).or_default() += 1,
            }
            Ok(())
        })?;
        let mut names = HashMap::new();
        d.each("Identity", &["display_name", "address"], |r| {
            names.insert(r.id, (r.text("display_name"), r.text("address")));
            Ok(())
        })?;
        // The organizer has a row beside the one as a guest, and each person counts once. By the
        // event and the address: where in the list of guests they are.
        let mut known: HashMap<(i64, String), usize> = HashMap::new();
        // By the event and the person: those without an address.
        let mut counted = HashSet::new();
        d.each("Participant", &["owner_id", "email", "identity_id"], |r| {
            let person = r.int("identity_id").filter(|i| names.contains_key(i));
            let identity = person.and_then(|i| names.get(&i));
            let (name, address) = identity.map_or(("", ""), |(n, a)| (n.as_str(), a.as_str()));
            let (name, address) = (d.shared(name)?, d.shared(address)?);
            let email = match r.text("email") {
                e if e.is_empty() => address.strip_prefix("mailto:").unwrap_or("").into(),
                e => e,
            };
            let Some(owner) = r.int("owner_id") else {
                return Ok(());
            };
            if email.contains('@') {
                let guests = of.guests.entry(owner).or_default();
                match known.entry((owner, email.to_lowercase())) {
                    Entry::Vacant(new) => {
                        new.insert(guests.len());
                        guests.push(json!({"name": name, "email": email}));
                    }
                    Entry::Occupied(at) => {
                        let guest = &mut guests[*at.get()];
                        if guest["name"] == "" {
                            guest["name"] = name.into();
                        }
                    }
                }
            } else if person.is_none_or(|p| counted.insert((owner, p))) {
                *of.other_guests.entry(owner).or_default() += 1;
            }
            Ok(())
        })?;
        Ok(of)
    }
}

/// What people are told about.
#[derive(Default)]
struct Notes {
    unknown_zones: u64,
    unknown_rules: u64,
    /// Events that do not come: no start, or a time that no calendar can show.
    without_date: u64,
    /// The iPhone keeps them, but its calendar does not show them.
    not_shown: u64,
    without_calendar: u64,
    /// Events of calendars beyond `MOST_CALENDARS`, and those calendars.
    of_too_many: u64,
    too_many: HashSet<i64>,
    more_rules: u64,
    /// Dates that a series leaves out, without that series.
    cancelled_alone: u64,
    other_reminders: u64,
    other_guests: u64,
}

/// One event of a calendar, before it is clear which others of that calendar come.
struct Event {
    columns: Row,
    id: i64,
    /// For one date of a repeated event, changed or cancelled: that event, and the date.
    instead_of: Option<(i64, i64)>,
    /// The dates that a repeated event leaves out, also those that were only changed.
    left_out: Vec<i64>,
    times: Times,
    unknown_zone: bool,
    unknown_rule: bool,
}

impl Event {
    /// A date that is cancelled is no event: it becomes a date that its series leaves out.
    fn is_cancelled_date(&self) -> bool {
        self.instead_of.is_some() && self.columns.get("eventStatus") == Some(&CANCELLED.into())
    }
}

/// The events of one calendar, now that all of them are known.
fn finish(mut events: Vec<Event>, of: &Of, notes: &mut Notes) -> Vec<Value> {
    let series = events.iter().filter(|e| e.instead_of.is_none());
    let series: HashSet<i64> = series.map(|e| e.id).collect();
    events.retain(|e| {
        let is_there = e.instead_of.is_some_and(|(of, _)| series.contains(&of));
        let is_alone = e.is_cancelled_date() && !is_there;
        notes.cancelled_alone += u64::from(is_alone);
        !is_alone
    });
    // A date that was changed is not left out: the one that replaced it says where it was.
    let mut changed: HashMap<i64, HashSet<i64>> = HashMap::new();
    for (series, date) in events.iter().filter_map(|e| e.instead_of) {
        changed.entry(series).or_default().insert(date);
    }
    for e in &mut events {
        if let Some(changed) = changed.get(&e.id) {
            e.left_out.retain(|date| !changed.contains(date));
        }
        let list = e.times.list(&e.left_out);
        if !list.is_empty() {
            e.columns.insert("exdate".into(), list.into());
        }
        if !e.is_cancelled_date() {
            notes.unknown_zones += u64::from(e.unknown_zone);
            notes.unknown_rules += u64::from(e.unknown_rule);
            let n = |all: &HashMap<i64, u64>| all.get(&e.id).copied().unwrap_or(0);
            notes.more_rules += n(&of.more_rules);
            notes.other_reminders += n(&of.other_reminders);
            notes.other_guests += n(&of.other_guests);
        }
    }
    let events = events.into_iter();
    events.map(|e| Value::Object(e.columns)).collect()
}

/// `place`: where it is. None: one of its times is missing or impossible.
fn event(r: &db::Row, place: String, of: &Of, zones: &mut Zones) -> Option<Event> {
    let whole_days = r.int("all_day") == Some(1);
    let start = unix(r.real("start_date")?)?;
    let end = match r.real("end_date") {
        Some(end) => unix(end)?.max(start),
        None => start,
    };
    let zone = r.text("start_tz");
    let mut unknown_zone = false;
    let times = match zone.as_str() {
        _ if whole_days => Times::WholeDays,
        FLOATING => Times::Floating(zones.here.clone()),
        "UTC" | "GMT" => Times::Utc,
        name => match zones.get(name) {
            Some(zone) => Times::Zone(name.into(), zone),
            None => {
                unknown_zone = !name.is_empty();
                Times::Utc
            }
        },
    };
    // An iPhone ends a day at 23:59:59, everybody else at the next midnight.
    let (start, end) = match whole_days {
        true => {
            let first = start.div_euclid(DAY) * DAY;
            let last = (end + DAY - 1).div_euclid(DAY) * DAY;
            (first, last.max(first + DAY))
        }
        false => (start, end),
    };
    let mut e = json!({
        "_id": r.id,
        "uid2445": r.text("unique_identifier"),
        "title": r.text("summary"),
        "start": times.moment(start)?,
        "end": times.moment(end)?,
        "dtstart": start * 1000,
        "dtend": end * 1000,
        "allDay": i64::from(whole_days),
        "availability": i64::from(r.int("availability") == Some(1)),
        "reminders": of.reminders.get(&r.id).cloned().unwrap_or_default(),
        "guests": of.guests.get(&r.id).cloned().unwrap_or_default(),
    });
    // Android has no field for them, and a link to a meeting is often all that an event is for.
    let mut about = r.text("description");
    for link in [r.text("url"), r.text("conference_url")] {
        if !link.is_empty() && !about.contains(&link) {
            about = format!("{about}\n{link}").trim_start().to_string();
        }
    }
    for (column, text) in [("eventLocation", place), ("description", about)] {
        if !text.is_empty() {
            e[column] = text.into();
        }
    }
    // Apple: 1 confirmed, 2 tentative, 3 cancelled. Android: 1, 0, 2.
    if let Some(status) = match r.int("status") {
        Some(1) => Some(1),
        Some(2) => Some(0),
        Some(3) => Some(CANCELLED),
        _ => None,
    } {
        e["eventStatus"] = status.into();
    }
    let (mut unknown_rule, mut left_out) = (false, Vec::new());
    if let Some((repeat, until)) = of.repeats.get(&r.id) {
        let until = until.and_then(unix).and_then(|at| times.until(at));
        let repeat = Repeat {
            until,
            ..repeat.clone()
        };
        match rule(&repeat) {
            Some(rule) => e["rrule"] = rule.into(),
            None => unknown_rule = true,
        }
        left_out = of.left_out.get(&r.id).cloned().unwrap_or_default();
    }
    let series = r.int("orig_item_id").filter(|n| *n > 0);
    let mut instead_of = None;
    if let (Some(series), Some(date)) = (series, r.real("orig_date")) {
        let date = unix(date)?;
        e["original_id"] = series.into();
        e["instance"] = times.moment(date)?;
        instead_of = Some((series, date));
    }
    let Value::Object(columns) = e else {
        return None;
    };
    Some(Event {
        columns,
        id: r.id,
        instead_of,
        left_out,
        times,
        unknown_zone,
        unknown_rule,
    })
}

/// `#RRGGBB` or `#RRGGBBAA`.
fn color(raw: &str) -> Option<i64> {
    i64::from_str_radix(raw.strip_prefix('#')?.get(..6)?, 16).ok()
}

/// One calendar of the iPhone. Small, since most of a crafted database can be calendars.
struct Calendar {
    /// The list that it is in.
    store: Option<i64>,
    title: String,
    color: Option<i64>,
    events: Vec<Event>,
}

impl Calendar {
    /// As Android keeps it.
    fn columns(&self, account: &str, here: &str) -> Value {
        let mut columns = json!({
            "calendar_displayName": self.title,
            "account_type": account,
            "calendar_timezone": here,
        });
        if let Some(color) = self.color {
            columns["calendar_color"] = color.into();
        }
        columns
    }
}

/// One calendar as a file of its own.
struct File {
    text: String,
    events: u64,
    /// Of an account, such as Google's.
    in_account: bool,
}

/// Every calendar with events, and what people are told about.
fn files(b: &IphoneBackup, here: &str) -> Result<(Vec<File>, Vec<String>)> {
    let d = database(b, "the calendars", CALENDARS)?;
    let accounts = Accounts::read(b)?;
    let (mut stores, mut servers) = (HashMap::new(), Told::new(&accounts));
    let wanted = ["name", "type", "external_id", "persistent_id"];
    d.each("Store", &wanted, |r| {
        let (kind, name) = (r.int("type").unwrap_or(0), r.text("name"));
        let ids = [r.text("external_id"), r.text("persistent_id")];
        let whose = accounts.whose(kind, &[&ids[0], &ids[1]], &name);
        stores.insert(r.id, (kind, whose, name));
        Ok(())
    })?;
    let mut calendars = BTreeMap::new();
    // Calendars that stay behind as a whole: their events are not counted one by one.
    let (mut subscribed, mut stay) = (Vec::new(), HashSet::new());
    let wanted = ["store_id", "title", "color", "subcal_url"];
    d.each("Calendar", &wanted, |r| {
        let store = r.int("store_id");
        let kind = store.and_then(|s| stores.get(&s));
        let kind = kind.map_or(0, |(kind, ..)| *kind);
        let title = r.text("title");
        if matches!(kind, SUBSCRIBED | BIRTHDAYS | REMINDERS) {
            stay.insert(r.id);
        }
        match kind {
            SUBSCRIBED => subscribed.push((title, r.text("subcal_url"))),
            BIRTHDAYS | REMINDERS => {}
            _ => {
                let calendar = Calendar {
                    store,
                    title,
                    color: color(&r.text("color")),
                    events: Vec::new(),
                };
                calendars.insert(r.id, calendar);
            }
        }
        Ok(())
    })?;
    let of = Of::read(&d)?;
    let mut zones = Zones {
        known: HashMap::new(),
        here: here.into(),
    };
    let mut notes = Notes::default();
    let mut filled = 0;
    d.each_of_main("CalendarItem", &ITEM, |r| {
        let is = |column: &str| r.int(column).unwrap_or(0) != 0;
        let of_calendar = r.int("calendar_id");
        let stays = of_calendar.is_some_and(|c| stay.contains(&c));
        if r.int("entity_type") != Some(EVENT) || stays {
            return Ok(());
        }
        if is("hidden") || is("phantom_master") || is("junk_status") {
            notes.not_shown += 1;
            return Ok(());
        }
        let Some(calendar) = of_calendar.and_then(|c| calendars.get_mut(&c)) else {
            notes.without_calendar += 1;
            return Ok(());
        };
        if calendar.events.is_empty() && filled == MOST_CALENDARS {
            notes.of_too_many += 1;
            notes.too_many.extend(of_calendar);
            return Ok(());
        }
        let place = r.int("location_id").and_then(|l| of.places.get(&l));
        let place = d.shared(place.map_or("", String::as_str))?;
        match event(r, place, &of, &mut zones) {
            Some(event) => {
                filled += usize::from(calendar.events.is_empty());
                calendar.events.push(event);
            }
            None => notes.without_date += 1,
        }
        Ok(())
    })?;
    let now = utc_iso(now_secs()).replace(['-', ':'], "");
    let mut files = Vec::new();
    for mut c in calendars.into_values() {
        let events = finish(std::mem::take(&mut c.events), &of, &mut notes);
        if events.is_empty() {
            continue;
        }
        let store = c.store.and_then(|s| stores.get(&s));
        if let Some((_, whose, name)) = store {
            servers.add(whose, name);
        }
        let account = match store {
            Some((_, Whose::Account(account), _)) => account,
            _ => LOCAL,
        };
        let columns = c.columns(account, here);
        files.push(file(b, &columns, &events, &mut zones, &now)?);
    }
    let mut told = servers.notes("the calendars");
    for (title, link) in subscribed {
        let how = match link.is_empty() {
            true => String::new(),
            false => format!(": {link}"),
        };
        told.push(format!("the subscribed calendar \"{title}\" was left out; subscribe to it again on the new phone{how}"));
    }
    told.extend(note(
        notes.unknown_zones,
        ["event", "events"],
        "had a time zone that phonehop does not know; the time is right, but a repeated one can be an hour off in summer",
    ));
    told.extend(note(
        notes.unknown_rules,
        ["event", "events"],
        "repeated in a way that phonehop does not know, so only the first date was copied",
    ));
    for (n, why) in [
        (notes.without_date, "without a usable date"),
        (notes.not_shown, "that the iPhone does not show either"),
        (
            notes.without_calendar,
            "of a calendar that is not in this backup",
        ),
    ] {
        told.extend(left_out(n, ["event", "events"], why));
    }
    let too_many = match notes.too_many.len() {
        1 => "1 more calendar".into(),
        n => format!("{n} more calendars"),
    };
    let too_many =
        format!("of {too_many}: phonehop copies {MOST_CALENDARS} calendars of an iPhone");
    told.extend(left_out(notes.of_too_many, ["event", "events"], &too_many));
    let cancelled = match notes.cancelled_alone {
        1 => "of a repeated event that does not come",
        _ => "of repeated events that do not come",
    };
    for (n, one_and_many, why) in [
        (
            notes.cancelled_alone,
            ["cancelled date", "cancelled dates"],
            cancelled,
        ),
        (
            notes.more_rules,
            ["more rule", "more rules"],
            "of events that repeat by several (Android takes one)",
        ),
        (
            notes.other_reminders,
            ["reminder", "reminders"],
            "at a fixed time or after the start of the event: Android has only those before it",
        ),
        (
            notes.other_guests,
            ["guest", "guests"],
            "without an e-mail address",
        ),
    ] {
        told.extend(left_out(n, one_and_many, why));
    }
    Ok((files, told))
}

/// No database is read here, and a crafted one can have any number of calendars: so each looks
/// for a stop. `now`: as iCalendar writes it.
fn file(
    b: &IphoneBackup,
    columns: &Value,
    events: &[Value],
    zones: &mut Zones,
    now: &str,
) -> Result<File> {
    b.look_for_a_stop()?;
    let text = ical::write(columns, &used(events, zones), events, now);
    Ok(File {
        events: text.matches("\r\nBEGIN:VEVENT\r\n").count() as u64,
        text,
        in_account: columns["account_type"] != LOCAL,
    })
}

/// How many `copy` will write.
pub fn count(b: &IphoneBackup, here: &str) -> Result<u64> {
    let (files, _) = files(b, here)?;
    Ok(files.iter().map(|f| f.events).sum())
}

/// `here`: the zone of this computer, for times that have none.
pub fn copy(
    b: &IphoneBackup,
    w: &mut PartSeriesWriter,
    count: &mut Count,
    here: &str,
) -> Result<Copied> {
    let (files, warnings) = files(b, here)?;
    let mut copied = Copied {
        warnings,
        ..Copied::default()
    };
    for (i, f) in files.iter().enumerate() {
        append(w, format!("calendar/{:04}.ics", i + 1), f.text.as_bytes())?;
        copied.count += f.events;
        copied.in_accounts += if f.in_account { f.events } else { 0 };
        count(copied.count);
    }
    Ok(copied)
}

/// The definitions of the zones that the events of a calendar name.
fn used(events: &[Value], zones: &mut Zones) -> Vec<String> {
    let events = events.iter().filter_map(Value::as_object);
    let names: BTreeSet<String> = events
        .clone()
        .filter_map(|e| Some(e.get("start")?["tz"].as_str()?.to_string()))
        .collect();
    let starts = events.filter_map(|e| text(e, "dtstart").parse::<i64>().ok());
    let first = starts.min().unwrap_or(0) / 1000 - DAY;
    let of = |name: &String| definition(name, &zones.get(name)?, first);
    names.iter().filter_map(of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::from_iphone::accounts;
    use crate::category::phone_data::from_iphone::tests::written;
    use crate::iphone::HOME;
    use crate::iphone::test_backup::TestBackup;
    use crate::model::category::CategoryId;

    const SQL: &str = "
        CREATE TABLE Store (ROWID INTEGER PRIMARY KEY, name TEXT, type INTEGER, external_id TEXT, persistent_id TEXT);
        CREATE TABLE Calendar (ROWID INTEGER PRIMARY KEY, store_id INTEGER, title TEXT, color TEXT, subcal_url TEXT);
        CREATE TABLE CalendarItem (ROWID INTEGER PRIMARY KEY, summary TEXT, location_id INTEGER, description TEXT, start_date REAL, start_tz TEXT, end_date REAL, all_day INTEGER, calendar_id INTEGER, orig_item_id INTEGER, orig_date REAL, status INTEGER, availability INTEGER, url TEXT, unique_identifier TEXT, hidden INTEGER, entity_type INTEGER, phantom_master INTEGER);
        CREATE TABLE Recurrence (ROWID INTEGER PRIMARY KEY, frequency INTEGER, interval INTEGER, week_start INTEGER, count INTEGER, end_date REAL, specifier TEXT, owner_id INTEGER);
        CREATE TABLE ExceptionDate (ROWID INTEGER PRIMARY KEY, owner_id INTEGER, date REAL);
        CREATE TABLE Alarm (ROWID INTEGER PRIMARY KEY, trigger_date REAL, trigger_interval INTEGER, calendaritem_owner_id INTEGER, disabled INTEGER);
        CREATE TABLE Location (ROWID INTEGER PRIMARY KEY, title TEXT, address TEXT);
        CREATE TABLE Participant (ROWID INTEGER PRIMARY KEY, owner_id INTEGER, email TEXT, identity_id INTEGER);
        CREATE TABLE Identity (display_name TEXT, address TEXT);
        INSERT INTO Store VALUES (1, 'Default', 0, NULL, NULL), (2, 'iCloud', 2, 'A-APPLE-CARDS', NULL), (3, 'Gmail', 2, 'A-GOOGLE-CARDS', NULL), (4, 'Subscribed', 4, NULL, NULL);
        INSERT INTO Calendar VALUES (1, 2, 'Privat', '#FF2D55FF', NULL), (2, 3, 'Arbeit', NULL, NULL), (3, 4, 'Feiertage', NULL, 'https://example.com/f.ics'), (4, 1, 'Leer', NULL, NULL);
        INSERT INTO Location VALUES (1, 'Praxis', 'Praxis\nHauptstr. 1');
        INSERT INTO CalendarItem VALUES
            (1, 'Training', 1, NULL, 795168000, 'Europe/Berlin', 795171600, 0, 1, 0, NULL, 1, 0, 'https://example.com/t', 'uid-1', 0, 2, 0),
            (2, 'Training, spät', NULL, NULL, 796384800, 'Europe/Berlin', 796388400, 0, 1, 1, 796377600, 0, 0, NULL, 'uid-1', 0, 2, 0),
            (3, 'Urlaub', NULL, 'Meer', 806889600, '_float', 807148799, 1, 1, 0, NULL, 0, 1, NULL, 'uid-3', 0, 2, 0),
            (4, 'Wecker', NULL, NULL, 806922000, '_float', 806922000, 0, 1, 0, NULL, 0, 0, NULL, 'uid-4', 0, 2, 0),
            (5, 'Mars', NULL, NULL, 806922000, 'Mars/Base', 806922000, 0, 1, 0, NULL, 0, 0, NULL, 'uid-5', 0, 2, 0),
            (6, 'Aufgabe', NULL, NULL, 806922000, 'UTC', 806922000, 0, 1, 0, NULL, 0, 0, NULL, 'uid-6', 0, 3, 0),
            (7, 'Meeting', NULL, NULL, 806922000, 'UTC', 806925600, 0, 2, 0, NULL, 0, 0, NULL, 'uid-7', 0, 2, 0),
            (8, 'Feiertag', NULL, NULL, 806889600, '_float', 806975999, 1, 3, 0, NULL, 0, 0, NULL, 'uid-8', 0, 2, 0);
        INSERT INTO Recurrence VALUES (1, 2, 1, 1, 0, 817000000, 'D=0SA', 1);
        INSERT INTO ExceptionDate VALUES (1, 1, 795772800), (2, 1, 796377600);
        INSERT INTO Alarm VALUES (1, NULL, -900, 1, 0), (2, 795160000, 0, 1, 0), (3, NULL, 32400, 3, 0);
        INSERT INTO Participant VALUES (1, 1, 'bo@example.com', 1);
        INSERT INTO Identity VALUES ('Bo', 'mailto:bo@example.com');";

    fn copied() -> (Copied, Vec<String>) {
        copied_with("")
    }

    /// The same calendars with more rows.
    fn copied_with(more: &str) -> (Copied, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, CALENDARS, &format!("{SQL}{more}"))
            .database(HOME, accounts::tests::PATH, accounts::tests::SQL)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, files) = written(CategoryId::Calendar, &b, "Europe/Berlin");
        let said = count(&b, "Europe/Berlin").unwrap();
        assert_eq!(said, copied.count, "what is said before is what comes");
        let text = |(_, data): (String, Vec<u8>)| String::from_utf8(data).unwrap();
        (copied, files.into_iter().map(text).collect())
    }

    #[test]
    fn calendars_as_android_keeps_them() {
        let (copied, files) = copied();
        assert_eq!((copied.count, copied.in_accounts, files.len()), (6, 1, 2));
        assert_eq!(copied.warnings.len(), 3, "{:?}", copied.warnings);
        assert!(copied.warnings[0].ends_with("on the new phone: https://example.com/f.ics"));
        assert!(copied.warnings[1].starts_with("1 event had a time zone"));
        assert_eq!(
            copied.warnings[2],
            "left out: 2 reminders at a fixed time or after the start of the event: Android has only those before it"
        );
        let own = &files[0];
        for line in [
            "X-APPLE-CALENDAR-COLOR:#FF2D55",
            "X-PHONEHOP-ACCOUNT:LOCAL",
            "DTSTART;TZID=Europe/Berlin:20260314T090000",
            "RRULE:FREQ=WEEKLY;UNTIL=20261122T002640Z;BYDAY=SA;WKST=MO",
            "EXDATE;TZID=Europe/Berlin:20260321T090000",
            "RECURRENCE-ID;TZID=Europe/Berlin:20260328T090000",
            "DTSTART;TZID=Europe/Berlin:20260328T110000",
            "LOCATION:Praxis\\nHauptstr. 1",
            "DESCRIPTION:https://example.com/t",
            "TRIGGER:-PT15M",
            "ATTENDEE;CN=\"Bo\":mailto:bo@example.com",
            "DTSTART;VALUE=DATE:20260728",
            "DTEND;VALUE=DATE:20260731",
            "TRANSP:TRANSPARENT",
            "DTSTART;TZID=Europe/Berlin:20260728T090000",
            "DTSTART:20260728T090000Z",
        ] {
            assert!(own.contains(&format!("\r\n{line}\r\n")), "{line}\n{own}");
        }
        assert_eq!(own.matches("BEGIN:VALARM").count(), 1);
        assert!(!own.contains("Aufgabe"));
        assert!(files[1].contains("X-PHONEHOP-ACCOUNT:com.google"));
        // What phonehop reads again is what it wrote.
        let calendar = ical::read(own).unwrap();
        assert_eq!(
            (calendar.account.as_str(), calendar.events.len()),
            ("LOCAL", 5)
        );
    }

    #[test]
    fn every_event_that_does_not_come_is_counted() {
        let (before, _) = copied();
        let (copied, files) = copied_with(
            "INSERT INTO CalendarItem VALUES
            (11, 'Ohne Beginn', NULL, NULL, NULL, 'UTC', 806925600, 0, 1, 0, NULL, 0, 0, NULL, 'uid-11', 0, 2, 0),
            (12, 'Beginn zu weit weg', NULL, NULL, 1e15, 'UTC', 1e15, 0, 1, 0, NULL, 0, 0, NULL, 'uid-12', 0, 2, 0),
            (13, 'Ende zu weit weg', NULL, NULL, 806922000, 'UTC', 1e15, 0, 1, 0, NULL, 0, 0, NULL, 'uid-13', 0, 2, 0),
            (14, 'Versteckt', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1, 0, NULL, 0, 0, NULL, 'uid-14', 1, 2, 0),
            (15, 'Nur ein Platzhalter', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1, 0, NULL, 0, 0, NULL, 'uid-15', 0, 2, 1),
            (16, 'Kalender weg', NULL, NULL, 806922000, 'UTC', 806925600, 0, 99, 0, NULL, 0, 0, NULL, 'uid-16', 0, 2, 0),
            (17, 'Versteckter Feiertag', NULL, NULL, 806889600, '_float', 806975999, 1, 3, 0, NULL, 0, 0, NULL, 'uid-17', 1, 2, 0);",
        );
        assert_eq!(copied.count, before.count, "{files:#?}");
        let more: Vec<&String> = copied
            .warnings
            .iter()
            .filter(|w| !before.warnings.contains(w))
            .collect();
        assert_eq!(
            more,
            [
                "left out: 3 events without a usable date",
                "left out: 2 events that the iPhone does not show either",
                "left out: 1 event of a calendar that is not in this backup",
            ]
        );
    }

    /// Numbers that no calendar can show, in every column that has a time.
    #[test]
    fn absurd_times_are_counted_too() {
        let (before, _) = copied();
        let (copied, _) = copied_with(
            "INSERT INTO CalendarItem VALUES
            (11, 'Ende', NULL, NULL, 806889600, '_float', 1e300, 1, 1, 0, NULL, 0, 0, NULL, 'uid-11', 0, 2, 0),
            (12, 'Beginn', NULL, NULL, 1e300, '_float', 1e300, 1, 1, 0, NULL, 0, 0, NULL, 'uid-12', 0, 2, 0),
            (13, 'Anfang der Zeit', NULL, NULL, -1e300, '_float', 806889600, 1, 1, 0, NULL, 0, 0, NULL, 'uid-13', 0, 2, 0),
            (14, 'Statt', NULL, NULL, 806889600, 'UTC', 806889600, 0, 1, 1, -1e300, 0, 0, NULL, 'uid-14', 0, 2, 0),
            (15, 'Serie', NULL, NULL, 806889600, 'UTC', 806889600, 0, 1, 0, NULL, 0, 0, NULL, 'uid-15', 0, 2, 0);
            INSERT INTO Recurrence VALUES (7, 1, 1, 1, 0, 1e300, NULL, 15);
            INSERT INTO ExceptionDate VALUES (7, 15, 1e300), (8, 15, -1e300);",
        );
        assert_eq!(copied.count, before.count + 1, "only the series");
        let told = "left out: 4 events without a usable date";
        assert!(
            copied.warnings.contains(&told.into()),
            "{:?}",
            copied.warnings
        );
    }

    #[test]
    fn an_unknown_way_to_repeat_is_counted() {
        let (before, _) = copied();
        let (copied, files) =
            copied_with("INSERT INTO Recurrence VALUES (7, 9, 1, 1, 0, NULL, NULL, 4);");
        assert_eq!(copied.count, before.count);
        assert_eq!(files[0].matches("\r\nRRULE:").count(), 1, "only Training");
        let told = "1 event repeated in a way that phonehop does not know, so only the first date was copied";
        assert!(
            copied.warnings.contains(&told.into()),
            "{:?}",
            copied.warnings
        );
    }

    /// The iPhone lists a changed date as one that the series leaves out. When the changed one does
    /// not come, or comes in another calendar, the date must stay out: else the old one is back.
    #[test]
    fn a_date_stays_out_when_what_replaced_it_does_not_come() {
        let (before, _) = copied();
        let (copied, files) = copied_with(
            "ALTER TABLE CalendarItem ADD COLUMN junk_status INTEGER;
            INSERT INTO ExceptionDate VALUES (3, 1, 796978800), (4, 1, 797583600), (5, 1, 798188400), (6, 1, 798793200);
            INSERT INTO CalendarItem VALUES
            (11, 'Versteckt', NULL, NULL, 796986000, 'Europe/Berlin', 796986000, 0, 1, 1, 796978800, 0, 0, NULL, 'uid-1', 1, 2, 0, 0),
            (12, 'Unerwünscht', NULL, NULL, 797590800, 'Europe/Berlin', 797590800, 0, 1, 1, 797583600, 0, 0, NULL, 'uid-1', 0, 2, 0, 1),
            (13, 'Ohne Beginn', NULL, NULL, NULL, 'Europe/Berlin', 798195600, 0, 1, 1, 798188400, 0, 0, NULL, 'uid-1', 0, 2, 0, 0),
            (14, 'Woanders', NULL, NULL, 798800400, 'Europe/Berlin', 798800400, 0, 2, 1, 798793200, 0, 0, NULL, 'uid-1', 0, 2, 0, 0);",
        );
        assert_eq!(copied.count, before.count + 1);
        let own = files[0].replace("\r\n ", "");
        let dates = own.lines().find(|l| l.starts_with("EXDATE"));
        assert_eq!(
            dates,
            Some(
                "EXDATE;TZID=Europe/Berlin:20260321T090000,20260404T090000,20260411T090000,20260418T090000,20260425T090000"
            )
        );
        assert!(own.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260328T090000"));
    }

    #[test]
    fn only_events_that_come_count_as_events_with_an_unknown_zone() {
        let (before, _) = copied();
        let (copied, _) = copied_with(
            "INSERT INTO CalendarItem VALUES
            (11, 'Statt wann', NULL, NULL, 806889600, 'Mars/Base', 806889600, 0, 1, 1, -1e300, 0, 0, NULL, 'uid-1', 0, 2, 0),
            (12, 'Fällt aus', NULL, NULL, 796982400, 'Mars/Base', 796982400, 0, 1, 1, 796978800, 3, 0, NULL, 'uid-1', 0, 2, 0);
            INSERT INTO Recurrence VALUES (7, 9, 1, 1, 0, NULL, NULL, 11);",
        );
        assert_eq!(copied.count, before.count);
        let more: Vec<&String> = copied
            .warnings
            .iter()
            .filter(|w| !before.warnings.contains(w))
            .collect();
        assert_eq!(more, ["left out: 1 event without a usable date"]);
    }

    /// Each costs memory and a file, and a small database can have any number. Empty ones do not
    /// count: they do not come anyway.
    #[test]
    fn of_too_many_calendars_the_rest_is_counted() {
        let many = |table: &str, from: usize, n: usize, row: &str| {
            format!(
                "WITH RECURSIVE r(n) AS (SELECT {from} UNION ALL SELECT n + 1 FROM r LIMIT {n}) INSERT INTO {table} SELECT {row} FROM r;"
            )
        };
        let event = "n, 'e', NULL, NULL, 806922000, 'UTC', 806925600, 0, n, 0, NULL, 0, 0, NULL, 'uid-' || n, 0, 2, 0";
        // Two calendars of `SQL` have events already.
        let more = [
            many("Calendar", 100, 50, "n, 1, 'leer', NULL, NULL"),
            many("Calendar", 1000, MOST_CALENDARS, "n, 1, 'c' || n, NULL, NULL"),
            many("CalendarItem", 1000, MOST_CALENDARS, event),
            "INSERT INTO CalendarItem VALUES (9000, 'x', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1000, 0, NULL, 0, 0, NULL, 'a', 0, 2, 0);".into(),
            format!(
                "INSERT INTO CalendarItem VALUES (9001, 'x', NULL, NULL, 806922000, 'UTC', 806925600, 0, {}, 0, NULL, 0, 0, NULL, 'b', 0, 2, 0);",
                1000 + MOST_CALENDARS - 1
            ),
        ];
        let (before, _) = copied();
        let (copied, files) = copied_with(&more.concat());
        assert_eq!(files.len(), MOST_CALENDARS);
        assert_eq!(copied.count, before.count + MOST_CALENDARS as u64 - 1);
        let told =
            "left out: 3 events of 2 more calendars: phonehop copies 1000 calendars of an iPhone";
        assert!(
            copied.warnings.contains(&told.into()),
            "{:?}",
            copied.warnings
        );
    }

    /// As for contacts: the calendar of an unknown account comes, and may come twice.
    #[test]
    fn calendars_of_an_unknown_account_say_that_they_may_come_twice() {
        // Of four lists of servers two have an event: one with an account that nobody knows, and
        // one of Yahoo.
        let sql = format!(
            "{SQL}
            INSERT INTO Store VALUES (5, 'Schule', 2, 'A-GONE', NULL), (6, 'Yahoo!', 2, NULL, 'A-YAHOO'), (7, 'Leer', 2, 'A-GONE', NULL), (8, 'Verein', 2, 'A-OWN-CARDS', NULL);
            INSERT INTO Calendar VALUES (5, 5, 'Stundenplan', NULL, NULL), (6, 6, 'Privat', NULL, NULL), (7, 7, 'Nichts', NULL, NULL), (8, 8, 'Nichts', NULL, NULL);
            INSERT INTO CalendarItem VALUES
            (11, 'Mathe', NULL, NULL, 806922000, 'UTC', 806925600, 0, 5, 0, NULL, 0, 0, NULL, 'uid-11', 0, 2, 0),
            (12, 'Kino', NULL, NULL, 806922000, 'UTC', 806925600, 0, 6, 0, NULL, 0, 0, NULL, 'uid-12', 0, 2, 0);"
        );
        let yahoo = format!(
            "{} INSERT INTO ZACCOUNTTYPE VALUES (4, 'com.apple.account.Yahoo'); INSERT INTO ZACCOUNT VALUES (7, 4, NULL, 'A-YAHOO', 'x');",
            accounts::tests::SQL
        );
        let told = |b: TestBackup| {
            let tmp = tempfile::tempdir().unwrap();
            b.database(HOME, CALENDARS, &sql).write(tmp.path());
            let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
            let (copied, _) = written(CategoryId::Calendar, &b, "Europe/Berlin");
            let mut told = copied.warnings;
            told.retain(|w| w.contains("account"));
            told
        };
        assert_eq!(
            told(TestBackup::new().database(HOME, accounts::tests::PATH, &yahoo)),
            [
                "the calendars of another server (Yahoo!) go to the phone itself; an account for that server on the new phone would bring them a second time",
                "phonehop cannot tell which account the calendars in \"Schule\" belong to. They go to the phone itself; if it is Google or another server, that account on the new phone would bring them a second time",
            ]
        );
        // The names tell iCloud and Gmail.
        assert_eq!(
            told(TestBackup::new().file(HOME, accounts::tests::PATH, b"damaged", 1)),
            [
                "the accounts of this iPhone backup could not be read, so phonehop has only the names of the lists to tell whose the calendars are",
                "phonehop cannot tell which account the calendars in \"Schule\", \"Yahoo!\" belong to. They go to the phone itself; if it is Google or another server, that account on the new phone would bring them a second time",
            ]
        );
    }

    /// The organizer has a row of their own beside the one as a guest, sometimes only that.
    #[test]
    fn nobody_is_a_guest_of_one_event_twice() {
        let (before, _) = copied();
        let (copied, files) = copied_with(
            "ALTER TABLE Participant ADD COLUMN entity_type INTEGER;
            INSERT INTO Identity VALUES ('', '/principal/'), ('Cy', 'mailto:cy@example.com'), ('Di', 'tel:+4930123');
            INSERT INTO Participant VALUES
            (11, 3, 'Cy@Example.com', 2, 8), (12, 3, 'bo@example.com', 1, 7), (13, 3, NULL, 3, 7),
            (14, 3, NULL, 4, 8), (15, 3, NULL, 4, 7), (16, 3, '', NULL, 7), (17, 3, '', NULL, 7),
            (18, 4, 'bo@example.com', 1, 8);",
        );
        let own = files[0].replace("\r\n ", "");
        let of = |uid: &str| -> Vec<&str> {
            let event = own.split("BEGIN:VEVENT").find(|e| e.contains(uid)).unwrap();
            let guests = event.lines().filter(|l| l.starts_with("ATTENDEE"));
            guests.collect()
        };
        // The name comes from the row that has one.
        let (cy, bo) = (
            "ATTENDEE;CN=\"Cy\":mailto:Cy@Example.com",
            "ATTENDEE;CN=\"Bo\":mailto:bo@example.com",
        );
        assert_eq!(of("UID:uid-3"), [cy, bo]);
        assert_eq!(of("UID:uid-4"), [bo], "who invited is not lost");
        let more = copied
            .warnings
            .iter()
            .filter(|w| !before.warnings.contains(w));
        // One person twice, and two of whom nothing is known.
        assert_eq!(
            more.collect::<Vec<_>>(),
            ["left out: 3 guests without an e-mail address"]
        );
    }

    /// Only what the iPhone shows, of events that come.
    #[test]
    fn parts_of_events_that_do_not_come_are_counted() {
        let (before, _) = copied();
        let (copied, files) = copied_with(
            "ALTER TABLE Alarm ADD COLUMN orig_alarm_id INTEGER;
            INSERT INTO CalendarItem VALUES
            (11, 'Versteckt', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1, 0, NULL, 0, 0, NULL, 'uid-11', 1, 2, 0),
            (12, 'Fällt aus', NULL, NULL, 796982400, 'UTC', 796982400, 0, 1, 1, 796978800, 3, 0, NULL, 'uid-1', 0, 2, 0),
            (13, 'Serie versteckt', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1, 11, 806922000, 3, 0, NULL, 'uid-11', 0, 2, 0),
            (14, 'Serie weg', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1, 99, 806922000, 3, 0, NULL, 'uid-99', 0, 2, 0),
            (15, 'Serie weg, verschoben', NULL, NULL, 806922000, 'UTC', 806925600, 0, 1, 99, 807008400, 1, 0, NULL, 'uid-99', 0, 2, 0);
            INSERT INTO Alarm VALUES
            (11, NULL, 600, 7, 0, 0), (12, 795160000, NULL, 7, 1, 0), (13, 795160000, NULL, 7, 0, 1),
            (14, NULL, 600, 11, 0, 0), (15, NULL, 600, 12, 0, 0), (16, NULL, 600, 88, 0, 0);
            INSERT INTO Identity VALUES ('Cy', 'tel:+4930123');
            INSERT INTO Participant VALUES (11, 1, NULL, 2), (12, 7, '', NULL), (13, 11, NULL, 2), (14, 12, NULL, 2);",
        );
        assert_eq!(copied.count, before.count + 1, "{files:#?}");
        assert!(!files[0].contains("Serie weg\r\n"));
        let more: Vec<&String> = copied
            .warnings
            .iter()
            .filter(|w| !before.warnings.contains(w))
            .collect();
        assert_eq!(
            more,
            [
                "left out: 1 event that the iPhone does not show either",
                "left out: 2 cancelled dates of repeated events that do not come",
                "left out: 3 reminders at a fixed time or after the start of the event: Android has only those before it",
                "left out: 2 guests without an e-mail address",
            ]
        );
    }

    /// Writing them reads no database, which would see the stop.
    #[test]
    fn a_stop_ends_the_writing_of_many_calendars() {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new().write(tmp.path());
        let stop = crate::stop::StopFlag::default();
        let b = IphoneBackup::open(tmp.path(), None, &stop).unwrap();
        let events = [json!({"title": "x", "start": {"text": "20260101T000000Z"}})];
        let columns = json!({"account_type": LOCAL});
        let mut zones = Zones {
            known: HashMap::new(),
            here: "UTC".into(),
        };
        let mut write = || file(&b, &columns, &events, &mut zones, "x");
        assert_eq!(write().unwrap().events, 1);
        stop.stop();
        let stopped = write();
        assert!(matches!(stopped, Err(crate::Error::Stopped)));
    }

    #[test]
    fn of_several_rules_the_first_comes_and_the_others_are_counted() {
        let (before, _) = copied();
        let (copied, files) = copied_with(
            "INSERT INTO Recurrence VALUES (5, 1, 1, 1, 0, NULL, NULL, 1), (3, 3, 1, 1, 0, NULL, 'M=1', 1), (4, 1, 1, 1, 0, NULL, NULL, 6);",
        );
        let rules = files[0].lines().filter(|l| l.starts_with("RRULE:"));
        let rules: Vec<&str> = rules.collect();
        let first = "RRULE:FREQ=WEEKLY;UNTIL=20261122T002640Z;BYDAY=SA;WKST=MO";
        assert_eq!(rules, [first], "the rule with the lowest number");
        assert_eq!(copied.count, before.count);
        let told = "left out: 2 more rules of events that repeat by several (Android takes one)";
        assert!(
            copied.warnings.contains(&told.into()),
            "{:?}",
            copied.warnings
        );
        assert_eq!(copied.warnings.len(), before.warnings.len() + 1);
    }

    #[test]
    fn the_definition_of_a_zone() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let text = definition("Europe/Berlin", &berlin, 1_767_225_600).unwrap();
        for lines in [
            "BEGIN:STANDARD\r\nDTSTART:20260101T010000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nTZNAME:CET\r\n",
            "BEGIN:DAYLIGHT\r\nDTSTART:20260329T020000\r\nRDATE:20270328T020000,",
            "BEGIN:STANDARD\r\nDTSTART:20261025T030000\r\nRDATE:20271031T030000,",
        ] {
            assert!(text.contains(lines), "{text}");
        }
        let kolkata = TimeZone::get("Asia/Kolkata").unwrap();
        let text = definition("Asia/Kolkata", &kolkata, 1_767_225_600).unwrap();
        assert_eq!(text.matches("BEGIN:").count(), 2);
        assert!(text.contains("TZOFFSETTO:+0530"));
    }

    #[test]
    fn impossible_times_are_no_event() {
        assert_eq!(Times::Utc.moment(i64::MAX), None);
        assert_eq!(color("#ÿÿÿÿ"), None);
        assert_eq!(color("#12"), None);
    }
}
