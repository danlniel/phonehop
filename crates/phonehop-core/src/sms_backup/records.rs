//! The entries of a file: texts, picture messages and calls, one at a time.

use std::io::Read;

use crate::Result;
use crate::sms_backup::tags::{Event, Tag, Tags, Value, Want};
use crate::stop::StopFlag;

/// More words than Android takes in one message.
pub const MOST_IN_WORDS: usize = 256 * 1024;
/// The files of one message are in memory together, here and again before they go to the phone.
pub const MOST_IN_FILES: u64 = 64 * 1024 * 1024;
/// Parts of a message, and people in it.
pub const MOST_PIECES: usize = 1000;
/// Numbers, names, types: all that is no message.
const SHORT: usize = 1000;
/// The people of a group are one attribute.
const PEOPLE: usize = 64 * 1024;
/// The first tag stands on the third line. Whoever only looks at a file reads no further than this:
/// a comment before it can go on for many GB.
const FIRST_TAG_WITHIN: u64 = 1024 * 1024;

const OF_A_TEXT: &[(&str, usize)] = &[
    ("address", SHORT),
    ("date", SHORT),
    ("date_sent", SHORT),
    ("type", SHORT),
    ("read", SHORT),
    ("status", SHORT),
    ("subject", MOST_IN_WORDS),
    ("body", MOST_IN_WORDS),
    ("service_center", SHORT),
    ("protocol", SHORT),
    ("locked", SHORT),
    ("sub_id", SHORT),
    ("contact_name", SHORT),
];
const OF_A_MESSAGE: &[(&str, usize)] = &[
    ("address", PEOPLE),
    ("contact_name", PEOPLE),
    ("date", SHORT),
    ("date_sent", SHORT),
    ("msg_box", SHORT),
    ("read", SHORT),
    ("sub", MOST_IN_WORDS),
    ("sub_cs", SHORT),
    ("ct_t", SHORT),
    ("ct_l", SHORT),
    ("m_type", SHORT),
    ("m_id", SHORT),
    ("m_cls", SHORT),
    ("m_size", SHORT),
    ("tr_id", SHORT),
    ("v", SHORT),
    ("pri", SHORT),
    ("rr", SHORT),
    ("d_rpt", SHORT),
    ("st", SHORT),
    ("resp_st", SHORT),
    ("retr_st", SHORT),
    ("exp", SHORT),
    ("locked", SHORT),
    ("sub_id", SHORT),
];
const OF_A_PART: &[(&str, usize)] = &[
    ("seq", SHORT),
    ("ct", SHORT),
    ("name", SHORT),
    ("chset", SHORT),
    ("cd", SHORT),
    ("fn", SHORT),
    ("cid", SHORT),
    ("cl", SHORT),
    ("ctt_s", SHORT),
    ("ctt_t", SHORT),
];
/// The words of a part. Those of all parts have one limit together.
const TEXT: &str = "text";
const OF_AN_ADDRESS: &[(&str, usize)] = &[("address", SHORT), ("type", SHORT), ("charset", SHORT)];
const OF_A_CALL: &[(&str, usize)] = &[
    ("number", SHORT),
    ("duration", SHORT),
    ("date", SHORT),
    ("type", SHORT),
    ("presentation", SHORT),
    ("subscription_id", SHORT),
    ("subscription_component_name", SHORT),
    ("post_dial_digits", SHORT),
    ("contact_name", SHORT),
];
const OF_THE_FILE: &[(&str, usize)] = &[
    ("count", SHORT),
    ("backup_set", SHORT),
    ("backup_date", SHORT),
];
const DATA: &str = "data";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Messages,
    Calls,
}

/// What a file says about itself in its first tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub kind: Kind,
    /// How many entries it says that it has.
    pub count: Option<u64>,
    /// Milliseconds since 1970.
    pub made_at: Option<i64>,
    /// Both files of one backup have the same.
    pub set: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Attributes(Vec<(&'static str, Value)>);

impl Attributes {
    /// The app writes `null` for what the phone did not say.
    pub fn text(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|(n, _)| *n == name);
        match found.map(|(_, value)| value) {
            Some(Value::Text(text)) if !text.is_empty() && text != "null" => Some(text),
            _ => None,
        }
    }

    pub fn number(&self, name: &str) -> Option<i64> {
        self.text(name)?.trim().parse().ok()
    }

    /// Whether this value was over its limit. It is not there then: most entries do without a name
    /// or an id, and none without its words.
    pub fn is_too_long(&self, name: &str) -> bool {
        self.0.contains(&(name, Value::TooLong))
    }
}

/// The file of a part.
#[derive(Debug, PartialEq, Eq)]
pub enum Data {
    /// The part is words, or the backup was made without its files.
    None,
    Here(Vec<u8>),
    /// How many bytes it has: nobody asked for them.
    Size(u64),
    /// Over `MOST_IN_FILES` with those before it.
    TooLarge,
    Damaged,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    pub columns: Attributes,
    pub data: Data,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub columns: Attributes,
    pub parts: Vec<Part>,
    pub people: Vec<Attributes>,
    /// More words, parts or people than a message can have.
    pub too_long: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Record {
    Text(Attributes),
    Message(Message),
    Call(Attributes),
}

impl Record {
    pub fn kind(&self) -> Kind {
        match self {
            Record::Text(_) | Record::Message(_) => Kind::Messages,
            Record::Call(_) => Kind::Calls,
        }
    }
}

/// How the reading of a file ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// Each first tag has its end. If not, the file was cut off. Somebody can have joined files
    /// into one, and then it has several.
    pub whole: bool,
    /// How many entries it says that it has, in all of its first tags.
    pub said: u64,
    /// Entries that nobody can read.
    pub broken: u64,
    /// All others.
    pub entries: u64,
}

fn known(list: &[(&'static str, usize)], name: &str) -> Option<(&'static str, Want)> {
    let found = list.iter().find(|(n, _)| *n == name);
    found.map(|(n, most)| (*n, Want::Text(*most)))
}

fn attributes(tag: Tag) -> Attributes {
    Attributes(tag.attributes)
}

/// How many entries a first tag says that there are.
fn count(of: &Attributes) -> Option<u64> {
    of.number("count")?.try_into().ok()
}

/// None: another kind of file.
pub fn head(from: &mut dyn Read, stop: &StopFlag) -> Result<Option<Head>> {
    let mut near = from.take(FIRST_TAG_WITHIN);
    let mut tags = Tags::new(&mut near, stop);
    let of_file = |_: &str, name: &str| known(OF_THE_FILE, name);
    let Some(Event::Open(tag)) = tags.next(&of_file)? else {
        return Ok(None);
    };
    let kind = match tag.name.as_str() {
        "smses" => Kind::Messages,
        "calls" => Kind::Calls,
        _ => return Ok(None),
    };
    let of = attributes(tag);
    Ok(Some(Head {
        kind,
        count: count(&of),
        made_at: of.number("backup_date").filter(|at| *at > 0),
        set: of.text("backup_set").unwrap_or_default().into(),
    }))
}

/// Gives `each` one entry after the other. `files`: with the files of the messages, not only
/// their size.
pub fn each(
    from: &mut dyn Read,
    files: bool,
    stop: &StopFlag,
    each: &mut dyn FnMut(Record) -> Result<()>,
) -> Result<Ended> {
    let mut tags = Tags::new(from, stop);
    let mut ended = Ended::default();
    let mut open: Option<Message> = None;
    let (mut words, mut bytes) = (MOST_IN_WORDS, MOST_IN_FILES);
    let (mut first_tags, mut their_ends) = (0_u64, 0_u64);
    loop {
        let wants = |tag: &str, name: &str| match tag {
            "sms" => known(OF_A_TEXT, name),
            "mms" => known(OF_A_MESSAGE, name),
            "part" if name == DATA && files => Some((DATA, Want::Bytes(bytes))),
            "part" if name == DATA => Some((DATA, Want::Size(bytes))),
            "part" if name == TEXT => Some((TEXT, Want::Text(words))),
            "part" => known(OF_A_PART, name),
            "addr" => known(OF_AN_ADDRESS, name),
            "call" => known(OF_A_CALL, name),
            "smses" | "calls" => known(OF_THE_FILE, name),
            _ => None,
        };
        let Some(event) = tags.next(&wants)? else {
            break;
        };
        let mut done = None;
        match event {
            Event::Broken => ended.broken += 1,
            Event::Open(tag) => match (tag.name.as_str(), open.as_mut()) {
                ("sms", _) => done = Some(Record::Text(attributes(tag))),
                ("call", _) => done = Some(Record::Call(attributes(tag))),
                ("mms", before) => {
                    // The one before it has no end.
                    ended.broken += u64::from(before.is_some());
                    (words, bytes) = (MOST_IN_WORDS, MOST_IN_FILES);
                    let closed = tag.closed;
                    let message = Message {
                        columns: attributes(tag),
                        ..Message::default()
                    };
                    match closed {
                        true => done = Some(Record::Message(message)),
                        false => open = Some(message),
                    }
                }
                ("part", Some(m)) if m.parts.len() < MOST_PIECES => {
                    let part = part(tag);
                    words = words.saturating_sub(part.columns.text(TEXT).map_or(0, str::len));
                    if let Data::Here(data) = &part.data {
                        bytes = bytes.saturating_sub(data.len() as u64);
                    }
                    if let Data::Size(size) = part.data {
                        bytes = bytes.saturating_sub(size);
                    }
                    m.too_long |= part.columns.is_too_long(TEXT);
                    m.parts.push(part);
                }
                ("addr", Some(m)) if m.people.len() < MOST_PIECES => {
                    m.people.push(attributes(tag));
                }
                ("part" | "addr", Some(m)) => m.too_long = true,
                ("smses" | "calls", _) => {
                    first_tags += 1;
                    their_ends += u64::from(tag.closed);
                    let said = count(&attributes(tag)).unwrap_or(0);
                    ended.said = ended.said.saturating_add(said);
                }
                _ => {}
            },
            Event::Close(name) => match name.as_str() {
                "mms" => done = open.take().map(Record::Message),
                "smses" | "calls" => {
                    their_ends += 1;
                    ended.broken += u64::from(open.take().is_some());
                }
                _ => {}
            },
        }
        if let Some(record) = done {
            stop.look()?;
            ended.entries += 1;
            each(record)?;
        }
    }
    let all_began = first_tags > 0 && first_tags >= tags.declared();
    ended.whole = all_began && first_tags == their_ends && !tags.damaged();
    ended.broken += u64::from(open.is_some());
    Ok(ended)
}

fn part(tag: Tag) -> Part {
    let (mut columns, mut data) = (Vec::new(), Data::None);
    for (name, value) in tag.attributes {
        data = match value {
            value if name != DATA => {
                columns.push((name, value));
                continue;
            }
            Value::Bytes(bytes) if !bytes.is_empty() => Data::Here(bytes),
            Value::Size(size) if size > 0 => Data::Size(size),
            Value::TooLong => Data::TooLarge,
            Value::Damaged => Data::Damaged,
            _ => Data::None,
        };
    }
    Part {
        columns: Attributes(columns),
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sms_backup::made_up;

    fn all(xml: &str, files: bool) -> (Vec<Record>, Ended) {
        let (mut all, stop) = (Vec::new(), StopFlag::default());
        let ended = each(&mut xml.as_bytes(), files, &stop, &mut |r| {
            all.push(r);
            Ok(())
        });
        (all, ended.unwrap())
    }

    #[test]
    fn a_file_says_what_it_is() {
        let stop = StopFlag::default();
        let of = |xml: &str| head(&mut xml.as_bytes(), &stop).unwrap();
        let messages = of(&made_up::messages(2, 1)).unwrap();
        assert_eq!((messages.kind, messages.count), (Kind::Messages, Some(3)));
        assert_eq!(messages.made_at, Some(1_767_232_800_000));
        assert_eq!(messages.set, of(&made_up::calls(1)).unwrap().set);
        // Silence writes no more than this.
        let short =
            of("<?xml version=\"1.0\"?><!-- File Created By Silence --><smses count=\"1\">");
        let short = short.unwrap();
        assert_eq!((short.count, short.made_at), (Some(1), None));
        for other in ["", "words", "<html><body/></html>", "<smses", "\u{0}\u{1}"] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    /// A comment without an end: whoever only looks at a file reads its beginning, not all of it.
    #[test]
    fn the_first_tag_is_near_the_beginning() {
        struct Endless(u64);
        impl Read for Endless {
            fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
                assert!(self.0 < 100 << 20, "it reads on and on");
                to.fill(b'x');
                self.0 += to.len() as u64;
                Ok(to.len())
            }
        }
        let (stop, mut endless) = (StopFlag::default(), Endless(0));
        let mut from = "<!--".as_bytes().chain(&mut endless);
        assert_eq!(head(&mut from, &stop).unwrap(), None);
        assert!(endless.0 <= 1 << 20, "{} bytes", endless.0);
        let after = |n: usize| {
            let xml = format!("<!--{}--><smses count=\"1\">", "x".repeat(n));
            head(&mut xml.as_bytes(), &stop).unwrap()
        };
        assert!(after(1_000_000).is_some() && after(1 << 20).is_none());
    }

    #[test]
    fn the_first_reading_counts_what_the_second_one_brings() {
        let xml = made_up::messages(3, 2);
        let ((sizes, a), (files, b)) = (all(&xml, false), all(&xml, true));
        assert_eq!((a, a.whole, a.entries, a.broken), (b, true, 5, 0));
        for (one, other) in sizes.iter().zip(&files) {
            match (one, other) {
                (Record::Message(one), Record::Message(other)) => {
                    assert_eq!(one.columns, other.columns);
                    assert_eq!((one.parts.len(), one.people.len()), (3, 2));
                    let Data::Here(data) = &other.parts[1].data else {
                        panic!("{:?}", other.parts[1]);
                    };
                    assert_eq!(one.parts[1].data, Data::Size(data.len() as u64));
                }
                (one, other) => assert_eq!(one, other),
            }
        }
        let Record::Text(first) = &sizes[0] else {
            panic!()
        };
        assert_eq!(first.text("body"), Some("Text 1 😀\n& more"));
        assert_eq!((first.text("subject"), first.text("no")), (None, None));
    }

    #[test]
    fn the_files_of_a_message_have_a_limit_together() {
        let data = "A".repeat(40 * 1024 * 1024 / 3 * 4);
        let part = format!("<part seq='0' ct='image/png' data='{data}'/>");
        let xml = format!(
            "<smses><mms>{part}{part}<part ct='text/plain' text='x'/></mms><mms>{part}</mms></smses>"
        );
        for files in [false, true] {
            let (found, ended) = all(&xml, files);
            assert_eq!((ended.whole, ended.entries), (true, 2));
            let [Record::Message(two), Record::Message(one)] = &found[..] else {
                panic!()
            };
            assert_ne!(two.parts[0].data, Data::TooLarge);
            assert_eq!(two.parts[1].data, Data::TooLarge);
            assert_eq!(two.parts[2].columns.text("text"), Some("x"));
            assert!(!two.too_long && one.parts[0].data != Data::TooLarge);
        }
    }

    /// Many short things can be as bad as a long one.
    #[test]
    fn words_parts_and_people_have_a_limit() {
        let of = |inside: String| {
            let (mut found, _) = all(&format!("<smses><mms>{inside}</mms></smses>"), false);
            let Record::Message(m) = found.remove(0) else {
                panic!()
            };
            assert!(m.parts.len() <= MOST_PIECES && m.people.len() <= MOST_PIECES);
            m.too_long
        };
        let words = |n: usize| format!("<part text='{}'/>", "x".repeat(n));
        assert!(!of(words(MOST_IN_WORDS)));
        assert!(of(words(MOST_IN_WORDS + 1)));
        assert!(of(words(MOST_IN_WORDS / 2 + 1).repeat(2)));
        assert!(!of("<part/>".repeat(1000)) && of("<part/>".repeat(1001)));
        assert!(!of("<addr/>".repeat(1000)) && of("<addr/>".repeat(1001)));
    }

    #[test]
    fn damage_costs_one_entry() {
        let xml = made_up::messages(3, 2);
        // Without the quote before `/>`, the first text runs into the second.
        let broken = xml.replacen("Person 0001 Example\"", "Person 0001 Example", 1);
        let (found, ended) = all(&broken, false);
        assert_eq!((found.len(), ended.broken, ended.whole), (4, 1, true));
        let no_end = xml.replacen("</mms>", "", 1);
        let (found, ended) = all(&no_end, false);
        assert_eq!((found.len(), ended.broken, ended.whole), (4, 1, true));
    }

    /// One wrong letter can make a tag look like the declaration of a document type.
    #[test]
    fn damage_that_looks_like_a_document_type_costs_one_entry() {
        let xml = made_up::messages(3, 2);
        for (from, to, come, broken) in [
            ("<sms ", "<!ms ", 4, 1),
            // The end, and the message that has none.
            ("</mms>", "<!mms>", 4, 2),
            // The message comes without it.
            ("<part ", "<!art ", 5, 1),
        ] {
            let (found, ended) = all(&xml.replacen(from, to, 1), false);
            let ended = (found.len(), ended.whole, ended.broken);
            assert_eq!(ended, (come, true, broken), "{to}");
        }
        let (found, ended) = all(&format!("{xml}<!x>"), false);
        assert_eq!((found.len(), ended.whole), (5, true));
    }

    /// What is done with an entry can take a while, and a piece of a file has hundreds.
    #[test]
    fn a_stop_counts_between_two_entries() {
        let (xml, stop, mut n) = (made_up::messages(5, 0), StopFlag::default(), 0);
        let ended = each(&mut xml.as_bytes(), false, &stop, &mut |_| {
            n += 1;
            stop.stop();
            Ok(())
        });
        assert!(matches!(ended, Err(crate::Error::Stopped)));
        assert_eq!(n, 1);
    }

    /// Whatever stands in a file, reading it ends, and says no more entries than it has.
    #[test]
    fn damaged_copies_end_in_order() {
        let xml = made_up::messages(3, 2).into_bytes();
        let marks = b"<>/\"'=&;# \0\n!?-x";
        let mut n = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n % below as u64) as usize
        };
        for _ in 0..3000 {
            let mut copy = xml.clone();
            for _ in 0..1 + random(4) {
                let at = random(copy.len());
                match random(3) {
                    0 => copy[at] = marks[random(marks.len())],
                    1 => drop(copy.drain(at..(at + 1 + random(200)).min(copy.len()))),
                    _ => copy.insert(at, marks[random(marks.len())]),
                }
            }
            let stop = StopFlag::default();
            let _ = head(&mut &copy[..], &stop);
            let mut entries = 0;
            let ended = each(&mut &copy[..], true, &stop, &mut |_| {
                entries += 1;
                Ok(())
            });
            if let Ok(ended) = ended {
                assert!(entries <= 6 && ended.entries == entries, "{ended:?}");
            }
        }
    }

    #[test]
    fn a_file_that_was_cut_off_says_so() {
        let xml = made_up::messages(2, 1);
        for end in 0..xml.len() - 1 {
            let Some(start) = xml.get(..end) else {
                continue;
            };
            let (found, ended) = all(start, false);
            assert!(!ended.whole && found.len() <= 3, "{end}");
        }
        let (_, ended) = all(&xml, false);
        assert!(ended.whole);
    }

    /// Somebody joined two files into one, and the second ends before its first tag does. All of
    /// its entries are missing then, and nothing else shows it.
    #[test]
    fn a_second_file_that_was_cut_off_says_so() {
        let (one, two) = (made_up::messages(2, 1), made_up::calls(2));
        let first_tag = two.find("<call ").unwrap();
        for end in 1..first_tag {
            let (found, ended) = all(&format!("{one}\n{}", &two[..end]), false);
            assert_eq!((found.len(), ended.whole), (3, false), "{:?}", &two[..end]);
        }
        // Without its end, a remark goes on to the end of the file.
        let endless = two.replacen("-->", "--", 1);
        let (found, ended) = all(&format!("{one}\n{endless}"), false);
        assert_eq!((found.len(), ended.whole), (3, false));
        let (found, ended) = all(&format!("{one}\n{two}\n"), false);
        assert_eq!((found.len(), ended.whole), (5, true));
    }

    /// The first tag of a second file, where the end of a message is missing.
    #[test]
    fn a_message_without_an_end_is_counted_at_the_end_of_its_file() {
        let cut = "<smses count='1'><mms date='1'><parts>";
        for (xml, broken) in [
            (format!("{cut}</smses>"), 1),
            (format!("{cut}</parts></mms></smses>"), 0),
            (
                format!("{cut}</smses><smses count='1'><mms date='2'/></smses>"),
                1,
            ),
        ] {
            let (found, ended) = all(&xml, false);
            assert_eq!((ended.broken, ended.whole), (broken, true), "{xml}");
            assert_eq!(found.len() as u64, ended.entries, "{xml}");
        }
    }
}
