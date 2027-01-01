//! Texts (`<sms …/>`) and picture messages (`<mms …>` with `<part …/>` and `<addr …/>`).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::converted::{left_out, plain_name};
use crate::category::phone_data::from_sms_backup::{
    BETWEEN_PEOPLE, FilesLeft, Judged, Known, MOST_OWN_NUMBERS, address, key, millis, seconds,
    visible_name,
};
use crate::category::phone_data::messages::{
    Mms, NOT_DOWNLOADED, OWN_NUMBER, PLAIN, Part, RECEIVED, SENT, bare_kind, ending, is_layout,
};
use crate::category::phone_data::people::{Numbers, is_person, is_rcs_group, the_others};
use crate::category::phone_data::text_files::{TextFiles, append};
use crate::category::phone_data::{Copied, Count, Row, keys};
use crate::format::part_writer::{PartSeriesWriter, append_json_entry};
use crate::sms_backup::Data;
use crate::sms_backup::records::{self, Attributes, Message};

const UTF_8: i64 = 106;
/// The types of an address in an MMS.
const FROM: i64 = 137;
const TO: i64 = 151;
/// What an MMS is: sent, or received and downloaded. The others are reports about one.
const WAS_SENT: i64 = 128;
const WAS_RECEIVED: i64 = 132;
/// Google's own notes, not words for people.
const PROTO: &str = "proto:";

const NUMBERS: [&str; 11] = [
    "m_size", "v", "pri", "rr", "d_rpt", "st", "resp_st", "retr_st", "exp", "locked", "sub_id",
];
const TEXTS: [&str; 5] = ["ct_t", "ct_l", "m_id", "m_cls", "tr_id"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Why {
    NeverSent,
    NotDownloaded,
    Report,
    WithoutDate,
    OfNobody,
    TooLong,
    OnlyFiles,
    Blank,
}

pub(super) fn notes(left: &BTreeMap<Why, u64>) -> Vec<String> {
    let messages = ["message", "messages"];
    let note = |(why, n): (&Why, &u64)| match why {
        Why::NeverSent => left_out(*n, messages, "never sent"),
        Why::NotDownloaded => left_out(
            *n,
            ["picture message", "picture messages"],
            "never downloaded by the old phone",
        ),
        Why::Report => left_out(
            *n,
            ["report", "reports"],
            "about a message that was delivered or read",
        ),
        Why::WithoutDate => left_out(*n, messages, "without a date or a type"),
        Why::OfNobody => left_out(*n, messages, "without a number or an address"),
        Why::TooLong => left_out(
            *n,
            messages,
            "too long for Android (over 256 KB of text, or over 1,000 files or people)",
        ),
        Why::OnlyFiles => left_out(
            *n,
            messages,
            "of files only, and none of them could be copied: not in the backup (it can be made without them), over 64 MB, or damaged",
        ),
        Why::Blank => left_out(*n, messages, "without any text or file"),
    };
    left.iter().filter_map(note).collect()
}

pub(super) fn notes_on_files(left: FilesLeft<u64>) -> Vec<String> {
    let rest = "the rest of the message comes";
    let whys = [
        format!("not in the backup (it can be made without them; {rest})"),
        format!("with damaged data ({rest})"),
        format!("(over 64 MB with the others of the same message; {rest})"),
    ];
    let files = ["file of a message", "files of messages"];
    let notes = left.into_iter().zip(whys);
    notes
        .filter_map(|(n, why)| left_out(n, files, &why))
        .collect()
}

fn is_settled(of_box: Option<i64>) -> bool {
    matches!(of_box, Some(RECEIVED | SENT))
}

pub(super) fn who(text: &Attributes) -> &str {
    text.text("address").and_then(address).unwrap_or_default()
}

pub(super) fn judge_text(text: &Attributes, known: &mut Known, backup: usize) -> Judged<Why> {
    let field = |name| text.text(name).unwrap_or_default().as_bytes();
    let end = keys::number(who(text));
    known.name(text.text("address"), text.text("contact_name"));
    if let Some(who) = text.text("address").and_then(address) {
        known.talks_alone(backup, who);
    }
    let of_box = text.number("type");
    let why = if millis(text.number("date")).is_none() || of_box.is_none() {
        Some(Why::WithoutDate)
    } else if !is_settled(of_box) {
        Some(Why::NeverSent)
    } else if text.is_too_long("body") || text.is_too_long("subject") {
        Some(Why::TooLong)
    } else if text.text("address").and_then(address).is_none() {
        Some(Why::OfNobody)
    } else {
        None
    };
    Judged {
        key: key(
            "sms",
            &[field("date"), field("type"), end.as_bytes(), field("body")],
        ),
        why,
        bytes: 0,
        picture: false,
        files_left: [0; 3],
    }
}

/// The people of the conversation, as the app names them: `+49170…~+49171…`. An RCS group has
/// only its own name there.
fn listed(m: &Message) -> Vec<&str> {
    let all = m.columns.text("address").unwrap_or_default();
    let all = all.split(BETWEEN_PEOPLE);
    let all = all.filter_map(address);
    all.filter(|a| is_person(a)).collect()
}

/// Each with its type.
fn people(m: &Message) -> impl Iterator<Item = (&str, i64)> {
    let all = m.people.iter();
    all.filter_map(|p| Some((address(p.text("address")?)?, p.number("type").unwrap_or(TO))))
}

/// A received message went to the people of its conversation and to nobody else but the owner
/// of the phone: Android leaves the owner out of the people, and not out of the receivers.
fn own_number<'a>(
    of_box: Option<i64>,
    listed: &[&str],
    people: &[(&'a str, i64)],
) -> Option<&'a str> {
    let own = match of_box {
        Some(SENT) => people.iter().find(|(_, kind)| *kind == FROM)?.0,
        Some(RECEIVED) if !listed.is_empty() => {
            let outside = |who: &str| !listed.iter().any(|one| keys::same_number(who, one));
            let mut others = people
                .iter()
                .filter(|(who, kind)| *kind == TO && outside(who));
            let own = others.next()?.0;
            others.next().is_none().then_some(own)?
        }
        _ => return None,
    };
    (own != OWN_NUMBER).then_some(own)
}

/// What a picture message says about the owner of the phone. `listed`: the people of its
/// conversation; `people`: its addresses, each with its type.
pub(super) fn learn(
    known: &mut Known,
    backup: usize,
    of_box: Option<i64>,
    listed: &[&str],
    people: &[(&str, i64)],
) {
    if let [one] = listed {
        known.talks_alone(backup, one);
    }
    if of_box == Some(RECEIVED) {
        let from = people.iter().filter(|(_, kind)| *kind == FROM);
        from.for_each(|(who, _)| known.wrote(backup, who));
    }
    if let Some(own) = own_number(of_box, listed, people) {
        let phone = known.phone(backup);
        // Whoever sent a message with this phone is its owner, also after a note to oneself.
        let numbers = match of_box {
            Some(SENT) => &mut phone.own,
            _ => &mut phone.perhaps_own,
        };
        numbers.add(own, MOST_OWN_NUMBERS);
    }
}

fn kind_of(part: &records::Part) -> &str {
    let known = part.columns.text("ct");
    known.unwrap_or(match part.data {
        Data::None => PLAIN,
        _ => "application/octet-stream",
    })
}

/// Words, layout or a file: something that can be written.
fn has_content(part: &records::Part) -> bool {
    part.columns.text("text").is_some() || matches!(part.data, Data::Here(_) | Data::Size(_))
}

/// Android keeps words and layout in the part itself. Everything else is a file, also when there
/// are words beside it.
fn is_words(part: &records::Part) -> bool {
    let kind = bare_kind(kind_of(part));
    kind == PLAIN || kind == "text/html" || is_layout(&kind)
}

/// A file that did not come: the backup was made without it, or it is damaged or too large.
fn is_lost(part: &records::Part) -> bool {
    match part.data {
        Data::Here(_) | Data::Size(_) => false,
        Data::None => !is_words(part),
        Data::Damaged | Data::TooLarge => !is_words(part) || part.columns.text("text").is_none(),
    }
}

fn files_left(m: &Message) -> FilesLeft<u16> {
    let [mut lost, mut damaged, mut too_large] = FilesLeft::default();
    for part in m.parts.iter().filter(|p| is_lost(p)) {
        match part.data {
            Data::Damaged => damaged += 1,
            Data::TooLarge => too_large += 1,
            _ => lost += 1,
        }
    }
    [lost, damaged, too_large]
}

fn subject(m: &Message) -> Option<&str> {
    let subject = m.columns.text("sub")?;
    (!subject.starts_with(PROTO)).then_some(subject)
}

fn id_of(m: &Message) -> Option<&str> {
    m.columns.text("m_id").or(m.columns.text("tr_id"))
}

/// Without a word, only the files say which message it is.
fn is_only_files(m: &Message) -> bool {
    let mut parts = m.parts.iter();
    !parts.any(|p| kind_of(p) == PLAIN && has_content(p))
}

/// The key that this message has in a backup that was made without files.
pub(super) fn key_without_files(m: &Message) -> Option<super::Key> {
    let by_its_files = id_of(m).is_none() && is_only_files(m);
    by_its_files.then(|| key_with(m, |_| 0))
}

/// Everybody that a message without an id names, as they are written. One with an id needs nobody
/// to be told from another.
pub(super) fn who_is_in(m: &Message) -> String {
    if id_of(m).is_some() {
        return String::new();
    }
    let mut who: Vec<&str> = people(m).map(|(who, _)| who).collect();
    if who.is_empty() {
        let all = m.columns.text("address").unwrap_or_default();
        who.extend(all.split(BETWEEN_PEOPLE).filter_map(address));
    }
    who.sort_unstable();
    who.join("~")
}

fn key_with(m: &Message, size: impl Fn(&Data) -> u64) -> super::Key {
    let of_box = m.columns.text("msg_box").unwrap_or_default();
    let date = seconds(m.columns.number("date")).unwrap_or(0).to_string();
    let all = |fields: &[&str]| {
        let fields: Vec<&[u8]> = fields.iter().map(|f| f.as_bytes()).collect();
        key("mms", &fields)
    };
    if let Some(id) = id_of(m) {
        return all(&[of_box, &date, id]);
    }
    // As for a text: only the ends of the numbers, because one number has several spellings.
    let who = who_is_in(m);
    let mut ends: Vec<String> = who.split(BETWEEN_PEOPLE).map(keys::number).collect();
    ends.sort_unstable();
    let ends = ends.join("~");
    let words = m.parts.iter().filter_map(|p| p.columns.text("text"));
    let words = words.collect::<Vec<_>>().join("\n");
    // Two pictures in one second without a word are two messages.
    let sizes = m.parts.iter().filter(|_| is_only_files(m));
    let sizes: Vec<String> = sizes.map(|p| size(&p.data).to_string()).collect();
    all(&[of_box, &date, &ends, &words, &sizes.join(",")])
}

fn bytes_of(data: &Data) -> u64 {
    match data {
        Data::Here(data) => data.len() as u64,
        Data::Size(size) => *size,
        _ => 0,
    }
}

pub(super) fn judge(m: &Message, known: &mut Known, backup: usize) -> Judged<Why> {
    let (others, addresses): (_, Vec<_>) = (listed(m), people(m).collect());
    if let [one] = others[..] {
        known.name(Some(one), m.columns.text("contact_name"));
    }
    let of_box = m.columns.number("msg_box");
    learn(known, backup, of_box, &others, &addresses);
    let arranges = |p: &records::Part| is_layout(&bare_kind(kind_of(p)));
    let mut parts = m.parts.iter().filter(|p| !arranges(p));
    let too_long = |name| m.columns.is_too_long(name);
    let why =
        if seconds(m.columns.number("date")).is_none() || of_box.is_none() || too_long("m_type") {
            Some(Why::WithoutDate)
        } else if m.columns.number("m_type") == Some(NOT_DOWNLOADED) {
            Some(Why::NotDownloaded)
        } else if !matches!(
            m.columns.number("m_type"),
            None | Some(WAS_SENT | WAS_RECEIVED)
        ) {
            Some(Why::Report)
        } else if !is_settled(of_box) {
            Some(Why::NeverSent)
        } else if m.too_long
            || too_long("sub")
            || too_long("address")
            || others.len() > records::MOST_PIECES
        {
            Some(Why::TooLong)
        } else if others.is_empty() && addresses.iter().all(|(who, _)| *who == OWN_NUMBER) {
            Some(Why::OfNobody)
        } else if subject(m).is_some() || parts.any(has_content) {
            None
        } else if m.parts.iter().any(is_lost) {
            Some(Why::OnlyFiles)
        } else {
            Some(Why::Blank)
        };
    Judged {
        key: key_with(m, bytes_of),
        why,
        bytes: m.parts.iter().map(|p| bytes_of(&p.data)).sum(),
        picture: true,
        files_left: files_left(m),
    }
}

fn row(columns: Value) -> Row {
    columns.as_object().cloned().unwrap_or_default()
}

fn text_row(text: &Attributes) -> Row {
    let mut sms = row(json!({
        "address": text.text("address").and_then(address),
        "date": text.number("date"),
        "type": text.number("type"),
        "read": i64::from(text.number("read") != Some(0)),
        "seen": 1,
        "body": text.text("body").unwrap_or_default(),
    }));
    for column in ["date_sent", "status", "protocol", "locked", "sub_id"] {
        if let Some(n) = text.number(column) {
            sms.insert(column.into(), n.into());
        }
    }
    for column in ["subject", "service_center"] {
        if let Some(text) = text.text(column) {
            sms.insert(column.into(), text.into());
        }
    }
    sms
}

/// Android keeps a subject as bytes, each written as a character. The app copies what it finds, so
/// a subject is mostly like that already; one in plain letters is made so.
fn stored(subject: &str) -> String {
    let bytes: Option<Vec<u8>> = subject.chars().map(|c| u8::try_from(c).ok()).collect();
    match bytes.is_some_and(|b| std::str::from_utf8(&b).is_ok()) {
        true => subject.into(),
        false => subject.bytes().map(char::from).collect(),
    }
}

fn message_row(m: &Message, only_text: bool) -> Row {
    let of = &m.columns;
    let of_box = of.number("msg_box");
    let kind = if of_box == Some(SENT) {
        WAS_SENT
    } else {
        WAS_RECEIVED
    };
    let mut mms = row(json!({
        "date": seconds(of.number("date")),
        "msg_box": of_box,
        "read": i64::from(of.number("read") != Some(0)),
        "seen": 1,
        "m_type": kind,
        "ct_t": "application/vnd.wap.multipart.related",
        "text_only": i64::from(only_text),
    }));
    if let Some(sent_at) = seconds(of.number("date_sent")) {
        mms.insert("date_sent".into(), sent_at.into());
    }
    for column in NUMBERS {
        if let Some(n) = of.number(column) {
            mms.insert(column.into(), n.into());
        }
    }
    for column in TEXTS {
        if let Some(text) = of.text(column) {
            mms.insert(column.into(), text.into());
        }
    }
    if let Some(subject) = subject(m) {
        mms.insert("sub".into(), stored(subject).into());
        mms.insert("sub_cs".into(), UTF_8.into());
    }
    mms
}

/// The others in the conversation, and the addresses of the message.
fn conversation(m: &Message, own: &Numbers) -> (Vec<String>, Vec<Row>) {
    let one = |who: &str, kind: i64, charset: i64| {
        row(json!({"address": who, "type": kind, "charset": charset}))
    };
    let mut all = listed(m);
    if all.is_empty() {
        all = people(m).map(|(who, _)| who).collect();
    }
    let others = the_others(&all, own);
    let charset = |p: &Attributes| p.number("charset").unwrap_or(UTF_8);
    let written = m.people.iter().filter_map(|p| {
        let who = address(p.text("address")?)?;
        Some(one(who, p.number("type").unwrap_or(TO), charset(p)))
    });
    let mut rows: Vec<Row> = written.collect();
    if rows.is_empty() {
        let sent = m.columns.number("msg_box") == Some(SENT);
        let from = match (sent, others.as_slice()) {
            (true, _) => Some(OWN_NUMBER),
            (false, [one]) => Some(one.as_str()),
            // Nothing says who of the group wrote it.
            _ => None,
        };
        rows.extend(from.map(|from| one(from, FROM, UTF_8)));
        let to = others.iter().filter(|o| Some(o.as_str()) != from);
        rows.extend(to.map(|o| one(o, TO, UTF_8)));
        if !sent {
            rows.push(one(OWN_NUMBER, TO, UTF_8));
        }
    }
    (others, rows)
}

/// What an RCS group is called.
fn group_name(m: &Message) -> Option<String> {
    let of = &m.columns;
    let is_group = of.text("address").is_some_and(is_rcs_group);
    let name = of.text("contact_name").filter(|_| is_group)?;
    visible_name(name).map(Into::into)
}

pub(super) struct Writer<'a, 'b> {
    w: &'a mut PartSeriesWriter,
    count: &'a mut Count<'b>,
    files: TextFiles,
    copied: Copied,
    folders: u64,
}

impl<'a, 'b> Writer<'a, 'b> {
    pub(super) fn new(w: &'a mut PartSeriesWriter, count: &'a mut Count<'b>) -> Self {
        Writer {
            w,
            count,
            files: TextFiles::new("sms", "jsonl"),
            copied: Copied::default(),
            folders: 0,
        }
    }

    fn done(&mut self) {
        self.copied.count += 1;
        (self.count)(self.copied.count);
    }

    pub(super) fn text(&mut self, text: &Attributes) -> Result<()> {
        let line = Value::Object(text_row(text));
        self.files.push(self.w, &format!("{line}\n"))?;
        self.done();
        Ok(())
    }

    /// `own`: the numbers of the phone that it was on.
    pub(super) fn message(&mut self, m: Message, own: &Numbers) -> Result<()> {
        self.folders += 1;
        let folder = format!("mms/{:06}", self.folders);
        let (thread, addrs) = conversation(&m, own);
        let (mut parts, mut data) = (Vec::new(), Vec::new());
        for part in m.parts.iter().filter(|p| has_content(p)) {
            let kind = kind_of(part);
            let mut columns =
                row(json!({"seq": part.columns.number("seq").unwrap_or(0), "ct": kind}));
            if let Some(charset) = part.columns.number("chset") {
                columns.insert("chset".into(), charset.into());
            }
            for column in ["name", "fn", "cl"] {
                let name = part.columns.text(column).map(plain_name);
                if let Some(name) = name.filter(|n| !n.is_empty()) {
                    columns.insert(column.into(), name.into());
                }
            }
            for column in ["cd", "cid", "ctt_s", "ctt_t", "text"] {
                if let Some(text) = part.columns.text(column) {
                    columns.insert(column.into(), text.into());
                }
            }
            let in_itself = is_words(part) && part.columns.text("text").is_some();
            let file = match &part.data {
                Data::Here(bytes) if !in_itself => {
                    let name = format!("{}.{}", parts.len(), ending(kind));
                    data.push((format!("{folder}/{name}"), bytes));
                    Some(name)
                }
                _ => None,
            };
            parts.push(Part { columns, file });
        }
        let message = Mms {
            mms: message_row(&m, data.is_empty()),
            thread,
            addrs,
            parts,
            group_name: group_name(&m),
        };
        append_json_entry(self.w, &format!("{folder}/message.json"), &message)?;
        for (path, bytes) in data {
            append(self.w, path, bytes)?;
        }
        self.done();
        Ok(())
    }

    pub(super) fn end(mut self, left: Vec<String>) -> Result<Copied> {
        self.files.finish(self.w)?;
        self.copied.picture_messages = Some(self.folders);
        self.copied.warnings = left;
        Ok(self.copied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::from_sms_backup::tests::{come, lines};
    use crate::category::phone_data::text;
    use crate::sms_backup::Kind;
    use crate::test_support::Written;

    fn messages(entries: &str) -> (Copied, Vec<Value>, Written) {
        let xml = format!("<smses>{entries}</smses>");
        let (_, copied, written) = come(Kind::Messages, &[("sms.xml", &xml)]);
        let texts = lines(&written);
        (copied, texts, written)
    }

    /// The picture messages among them.
    fn mms(entries: &str) -> Vec<Mms> {
        let (_, _, written) = messages(entries);
        let all = written
            .iter()
            .filter(|(name, _)| name.ends_with("message.json"));
        all.map(|(_, data)| serde_json::from_slice(data).unwrap())
            .collect()
    }

    fn who(m: &Mms) -> Vec<String> {
        let one = |a: &Row| format!("{} {}", text(a, "type"), text(a, "address"));
        m.addrs.iter().map(one).collect()
    }

    const WORDS: &str = "<parts><part ct='text/plain' text='hi'/></parts>";

    #[test]
    fn texts_as_android_keeps_them() {
        let (copied, texts, _) = messages(
            r#"<sms protocol="0" address="+49 170 1234567" date="1767229200123" type="1" subject="null" body="Hi &#55357;&#56397;" toa="null" sc_toa="null" service_center="+491" read="0" status="-1" locked="0" date_sent="1767229199000" sub_id="3" contact_name="Ada" />
            <sms address="Bank" date="1767229200124" type="2" body="null" read="1" status="0" />
            <sms address="x@bot.rcs.google.com" date="1767229200125" type="1" body="null pointer" contact_name="Shop" />"#,
        );
        assert_eq!((copied.count, copied.picture_messages), (3, Some(0)));
        assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);
        assert_eq!(
            texts[0],
            json!({
                "address": "+49 170 1234567", "date": 1_767_229_200_123_i64, "type": 1, "read": 0,
                "seen": 1, "body": "Hi \u{1f44d}", "date_sent": 1_767_229_199_000_i64, "status": -1,
                "protocol": 0, "locked": 0, "sub_id": 3, "service_center": "+491",
            })
        );
        assert_eq!(
            (&texts[1]["body"], &texts[1]["type"]),
            (&json!(""), &json!(2))
        );
        assert_eq!(texts[2]["body"], "null pointer");
        assert_eq!(texts[2]["read"], 1, "nothing rings for an old message");
    }

    #[test]
    fn a_picture_message_as_android_keeps_it() {
        let (copied, _, written) = messages(
            r#"<mms date="1767229200123" date_sent="1767229199" ct_t="application/vnd.wap.multipart.related" msg_box="1" address="+491701234567" m_id="id-1" tr_id="T1" m_type="132" m_size="77" exp="null" v="18" pri="129" read="1" sub_id="2" sub="GrÃ¼Ã&#159;e" sub_cs="106" text_only="0" restricted="0" creator="x">
            <parts>
              <part seq="-1" ct="application/smil" name="null" cid="&lt;smil&gt;" cl="smil.xml" text="&lt;smil/&gt;" />
              <part seq="0" ct="image/jpeg" name="../../DCIM/p.jpg" chset="null" cl="p.jpg" text="null" data="Zm9v" />
              <part seq="0" ct="text/plain" chset="106" cl="t.txt" text="Look" />
            </parts>
            <addrs><addr address="+491701234567" type="137" charset="106" /><addr address="insert-address-token" type="151" charset="106" /></addrs></mms>"#,
        );
        assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);
        let names: Vec<&str> = written.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["mms/000001/message.json", "mms/000001/1.jpg"]);
        assert_eq!(written[1].1, b"foo");
        let m: Mms = serde_json::from_slice(&written[0].1).unwrap();
        assert_eq!(
            Value::Object(m.mms.clone()),
            json!({
                "date": 1_767_229_200, "date_sent": 1_767_229_199, "msg_box": 1, "read": 1,
                "seen": 1, "m_type": 132, "ct_t": "application/vnd.wap.multipart.related",
                "text_only": 0, "m_size": 77, "v": 18, "pri": 129, "sub_id": 2, "m_id": "id-1",
                "tr_id": "T1", "sub": "Gr\u{c3}\u{bc}\u{c3}\u{9f}e", "sub_cs": 106,
            })
        );
        assert_eq!(m.thread, ["+491701234567"]);
        assert_eq!(who(&m), ["137 +491701234567", "151 insert-address-token"]);
        assert_eq!(m.parts[1].file.as_deref(), Some("1.jpg"));
        assert_eq!(text(&m.parts[1].columns, "name"), "p.jpg");
        assert_eq!(text(&m.parts[2].columns, "text"), "Look");
    }

    /// Whether the app wrote the bytes or the letters, Android gets the bytes.
    #[test]
    fn a_subject_with_any_letter() {
        let bytes = |s: &str| s.bytes().map(char::from).collect::<String>();
        for plain in ["Plan", "Grüße", "日本 😀", "é"] {
            assert_eq!(stored(plain), bytes(plain));
            assert_eq!(stored(&bytes(plain)), bytes(plain), "{plain}");
        }
        let of = |sub: &str| {
            let entry = format!("<mms date='9' msg_box='1' address='5' sub='{sub}'>{WORDS}</mms>");
            text(&mms(&entry)[0].mms, "sub")
        };
        assert_eq!(
            (of("proto:CkIK"), of("null"), of("Plan")),
            ("".into(), "".into(), "Plan".into())
        );
    }

    #[test]
    fn who_is_in_a_conversation() {
        let of = |attributes: &str, people: &str| {
            let one_to_one = format!(
                "<mms date='1' msg_box='1' address='+4930111'>{WORDS}<addrs><addr address='+4930111' type='137'/><addr address='+4930999' type='151'/></addrs></mms>"
            );
            let entry =
                format!("<mms date='2000000' {attributes}>{WORDS}<addrs>{people}</addrs></mms>");
            mms(&format!("{one_to_one}{entry}")).remove(1)
        };
        let group = [
            addr("+4930222", 137),
            addr("+4930999", 151),
            addr("+4930111", 151),
        ]
        .concat();

        let m = of("msg_box='1' address='+4930111~+4930222'", &group);
        assert_eq!(m.thread, ["+4930111", "+4930222"]);
        assert_eq!(who(&m)[0], "137 +4930222", "who of the group wrote it");
        // An RCS group: only its own name, and the phone's own number among the others.
        let m = of(
            "msg_box='1' address='abc@rcs.google.com' contact_name='Chess club'",
            &group,
        );
        assert_eq!(m.thread, ["+4930222", "+4930111"]);
        assert_eq!(m.group_name.as_deref(), Some("Chess club"));
        assert_eq!(of("msg_box='1'", &group).thread, ["+4930222", "+4930111"]);
        // The app may name the own number beside the others.
        let m = of("msg_box='1' address='+4930111~+4930999~+4930222'", &group);
        assert_eq!(m.thread, ["+4930111", "+4930222"]);
        // A company.
        let m = of(
            "msg_box='1' address='x@bot.rcs.google.com' contact_name='Shop'",
            "",
        );
        assert_eq!((m.thread.len(), m.group_name), (1, None));
        // Without the addresses, as far as one can know.
        let m = of("msg_box='1' address='+4930111'", "");
        assert_eq!(who(&m), ["137 +4930111", "151 insert-address-token"]);
        let m = of("msg_box='2' address='+4930111~+4930222'", "");
        assert_eq!(
            who(&m),
            ["137 insert-address-token", "151 +4930111", "151 +4930222"]
        );
        let m = of("msg_box='1' address='+4930111~+4930222'", "");
        assert_eq!(
            who(&m),
            ["151 +4930111", "151 +4930222", "151 insert-address-token"]
        );
    }

    /// A message of a group that names only its sender looks as if the other one were the owner.
    #[test]
    fn a_friend_is_not_taken_for_the_owner() {
        let odd = format!(
            "<mms date='1' msg_box='1' address='+4930111'>{WORDS}<addrs><addr address='+4930111' type='137'/><addr address='+4930222' type='151'/></addrs></mms>"
        );
        let group =
            format!("<mms date='2000000' msg_box='1' address='+4930111~+4930222'>{WORDS}</mms>");
        let text = "<sms address='+49 30 222' date='5' type='1' body='x'/>";
        let of = |text: &str| mms(&format!("{odd}{group}{text}")).remove(1).thread;
        assert_eq!(of(""), ["+4930111"]);
        assert_eq!(of(text), ["+4930111", "+4930222"]);
    }

    /// Whoever sent a message with this phone is its owner, also after a note to oneself.
    #[test]
    fn the_owner_is_no_member_of_a_group() {
        let own = "+49305550999";
        let group = |address: &str| {
            format!(
                "<mms date='2000000' msg_box='2' address='{address}' contact_name=' '>{WORDS}<addrs><addr address='{own}' type='137'/><addr address='+49305550111' type='151'/><addr address='+49305550222' type='151'/></addrs></mms>"
            )
        };
        let note = "<sms address='030 5550999' date='5' type='2' body='milk'/>";
        for address in [
            "+49305550111~+49305550222~+49305550999",
            "abc@rcs.google.com",
        ] {
            let m = mms(&format!("{note}{}", group(address))).remove(0);
            assert_eq!(m.thread, ["+49305550111", "+49305550222"], "{address}");
            assert_eq!(m.group_name, None, "blanks are no name");
        }
        // The note itself has a conversation: the one with oneself.
        let picture = format!(
            "<mms date='1000' msg_box='2' address='{own}'>{WORDS}<addrs><addr address='{own}' type='137'/><addr address='{own}' type='151'/></addrs></mms>"
        );
        assert_eq!(mms(&picture)[0].thread, [own]);
    }

    /// Android leaves the phone's own number out of the people of a conversation, and not out of
    /// the receivers of a message: the one receiver beyond them is the owner, also in a group.
    #[test]
    fn a_group_of_picture_messages_tells_the_owner() {
        let (own, ada, bo) = ("+49305550999", "+49305550111", "+49305550222");
        let people = [addr(ada, 137), addr(own, 151), addr(bo, 151)].concat();
        let rcs = format!(
            "<mms date='2000000' msg_box='1' address='abc@rcs.google.com' m_id='r'>{WORDS}<addrs>{people}</addrs></mms>"
        );
        assert_eq!(
            mms(&rcs)[0].thread,
            [ada, own, bo],
            "nothing tells the owner"
        );
        let group = format!(
            "<mms date='1000000' msg_box='1' address='{ada}~{bo}' m_id='g'>{WORDS}<addrs>{people}</addrs></mms>"
        );
        let all = mms(&format!("{group}{rcs}"));
        assert_eq!(all[1].thread, [ada, bo]);
        // Nobody to tell apart from the owner: a group without the owner among its receivers.
        let without = [addr(ada, 137), addr(bo, 151)].concat();
        let group = format!(
            "<mms date='1000000' msg_box='1' address='{ada}~{bo}' m_id='g'>{WORDS}<addrs>{without}</addrs></mms>"
        );
        let all = mms(&format!("{group}{rcs}"));
        assert_eq!(all[1].thread, [ada, own, bo]);
    }

    /// Android leaves the only one in the To of a message out of its conversation, as if that were
    /// the owner, also when it is Cy and the owner is in the Cc. Cy wrote in the RCS group, so Cy
    /// is not the owner.
    #[test]
    fn who_wrote_to_the_phone_is_not_taken_for_its_owner() {
        let (own, ada) = ("+49305550999", "+49305550111");
        let (bo, cy) = ("+49305550222", "+49305550333");
        let to_cy = [addr(ada, 137), addr(cy, 151), addr(bo, 130), addr(own, 130)].concat();
        let group = format!(
            "<mms date='1000000' msg_box='1' address='{ada}~{bo}' m_id='g'>{WORDS}<addrs>{to_cy}</addrs></mms>"
        );
        for cy in [cy, "030 5550333"] {
            let of_cy = [addr(own, 151), addr(ada, 151), addr(bo, 151), addr(cy, 137)].concat();
            let rcs = format!(
                "<mms date='2000000' msg_box='1' address='abc@rcs.google.com' m_id='r'>{WORDS}<addrs>{of_cy}</addrs></mms>"
            );
            let all = mms(&format!("{group}{rcs}"));
            assert_eq!(all[1].thread, [own, ada, bo, cy]);
        }
    }

    fn addr(who: &str, kind: i64) -> String {
        format!("<addr address='{who}' type='{kind}'/>")
    }

    /// The conversations of the messages with this id, in the order of the files.
    fn threads(files: &[(&str, &str)], id: &str) -> Vec<Vec<String>> {
        let (_, _, written) = come(Kind::Messages, files);
        let all = written
            .iter()
            .filter(|(name, _)| name.ends_with("message.json"));
        let all = all.map(|(_, data)| serde_json::from_slice::<Mms>(data).unwrap());
        let all = all.filter(|m| text(&m.mms, "m_id").starts_with(id));
        all.map(|m| m.thread).collect()
    }

    /// Two people keep their files in one folder. In a group of both, each of them is the owner
    /// in the own files and somebody to write to in those of the other one.
    #[test]
    fn two_people_with_their_files_in_one_folder() {
        let (ada, bob, cy) = ("+49305550111", "+49305550222", "+49305550333");
        let sent = |own: &str| {
            let people = addr(own, 137) + &addr(cy, 151);
            format!(
                "<mms date='1000' msg_box='2' m_id='sent-{own}' address='{cy}'>{WORDS}<addrs>{people}</addrs></mms>"
            )
        };
        let group = |own: &str| {
            let people = [ada, bob, cy].map(|who| addr(who, if who == cy { 137 } else { 151 }));
            format!(
                "<mms date='2000' msg_box='1' m_id='group-{own}' address='{ada}~{bob}~{cy}'>{WORDS}<addrs>{}</addrs></mms>",
                people.concat()
            )
        };
        let file = |set: &str, entries: &[String]| {
            format!("<smses backup_set='{set}'>{}</smses>", entries.concat())
        };
        for sets in [["a", "b"], ["", ""]] {
            let of_ada = file(sets[0], &[sent(ada), group(ada)]);
            let of_bob = file(sets[1], &[sent(bob), group(bob)]);
            let files = [("a.xml", &*of_ada), ("b.xml", &*of_bob)];
            let mut found = threads(&files, "group");
            found.sort();
            assert_eq!(found, [[ada, cy], [bob, cy]], "{sets:?}");
        }
        // Two files of one backup are of one phone.
        let files = [
            ("a.xml", &*file("a", &[sent(ada)])),
            ("a-2.xml", &*file("a", &[group(ada)])),
            ("b.xml", &*file("b", &[sent(bob)])),
        ];
        assert_eq!(threads(&files, "group"), [[bob, cy]]);
        // A file that does not say whose it is: everybody stays, so that nobody is missing.
        let files = [
            ("a.xml", &*file("a", &[sent(ada)])),
            ("b.xml", &*file("b", &[sent(bob)])),
            ("c.xml", &*file("c", &[group(ada)])),
        ];
        assert_eq!(threads(&files, "group"), [[ada, bob, cy]]);
    }

    /// The files of one person help each other: one of a night can hold just a few messages.
    #[test]
    fn the_files_of_one_person_say_together_who_that_is() {
        let (own, bob, cy) = ("+49305550111", "+49305550222", "+49305550333");
        let sent = |own: &str| {
            let people = addr(own, 137) + &addr(cy, 151);
            format!(
                "<smses backup_set='{own}'><mms date='1000' msg_box='2' m_id='sent-{own}' address='{cy}'>{WORDS}<addrs>{people}</addrs></mms></smses>"
            )
        };
        let group = format!(
            "<smses backup_set='g'><mms date='2000' msg_box='1' m_id='group' address='{own}~{bob}~{cy}'>{WORDS}</mms></smses>"
        );
        let files = [
            ("1.xml", &*sent(own)),
            ("2.xml", &*group),
            ("3.xml", &*sent("030 5550111")),
        ];
        assert_eq!(threads(&files, "group"), [[bob, cy]]);
        // Two numbers of one person, who wrote from one to the other.
        let second = "+49305550444";
        let both = sent(own).replace("</smses>", "") + sent(second).split_once('>').unwrap().1;
        let note = format!("<sms address='{second}' date='5' type='2' body='milk'/>");
        let all = format!("{own}~{second}~{bob}~{cy}");
        let group = format!(
            "{note}<mms date='2000' msg_box='1' m_id='group' address='{all}'>{WORDS}</mms></smses>"
        );
        let group = sent("030 5550111").replace("</smses>", &group);
        let files = [("1.xml", &*both), ("2.xml", &*group)];
        assert_eq!(threads(&files, "group"), [[bob, cy]]);
    }

    /// Many phones write no number of their own into a sent message. Then only the files of the
    /// other person name an owner, and that is not the owner of these.
    #[test]
    fn the_owner_of_other_files_is_somebody_to_write_to() {
        let (ada, bob, cy) = ("+49305550111", "+49305550222", "+49305550333");
        let message = |of_box: i64, id: &str, address: &str, people: &[(&str, i64)]| {
            let people: String = people.iter().map(|(who, kind)| addr(who, *kind)).collect();
            format!(
                "<mms date='1000' msg_box='{of_box}' m_id='{id}' address='{address}'>{WORDS}<addrs>{people}</addrs></mms>"
            )
        };
        let text = |who: &str| format!("<sms address='{who}' date='500' type='1' body='x'/>");
        let sent = |own: &str| message(2, &format!("sent-{own}"), cy, &[(own, 137), (cy, 151)]);
        let everybody = format!("{ada}~{bob}~{cy}");
        let group = |id: &str, from: &str| {
            let kind = |who: &str| if who == from { 137 } else { 151 };
            let people = [ada, bob, cy].map(|who| (who, kind(who)));
            message(1, id, &everybody, &people)
        };
        let file = |set: &str, entries: &[String]| {
            format!("<smses backup_set='{set}'>{}</smses>", entries.concat())
        };
        let of_bob = file("b", &[text(ada), sent(bob), group("group-b", cy)]);
        let hidden = || vec![sent(OWN_NUMBER), group("group-a", cy)];
        let from_bob = message(1, "from-bob", bob, &[(bob, 137), (ada, 151)]);
        for (why, more) in [
            ("they write to each other", vec![text(bob)]),
            ("in another spelling", vec![text("030 5550222")]),
            ("a picture that names both", vec![from_bob]),
            ("Bob wrote in a group", vec![group("other", bob)]),
        ] {
            let of_ada = file("a", &[hidden(), more].concat());
            for files in [
                [("a.xml", &*of_ada), ("b.xml", &*of_bob)],
                [("b.xml", &*of_ada), ("a.xml", &*of_bob)],
            ] {
                assert_eq!(threads(&files, "group-a"), [[ada, bob, cy]], "{why}");
                assert_eq!(threads(&files, "group-b"), [[ada, cy]], "{why}");
            }
        }
        // Texts and picture messages of one backup can be in two files.
        let files = [
            ("a.xml", &*file("a", &hidden())),
            ("a-2.xml", &*file("a", &[text(bob)])),
            ("b.xml", &*of_bob),
        ];
        assert_eq!(threads(&files, "group-a"), [[ada, bob, cy]]);
    }

    /// As with texts: two spellings of a number are one, and two people with the same last digits
    /// are two.
    #[test]
    fn a_message_without_an_id_goes_by_the_numbers_of_its_people() {
        let file = |at: i64, people: &[&str], in_addresses: bool, part: &str| {
            let addrs: String = people.iter().map(|who| addr(who, 151)).collect();
            let (address, addrs) = match in_addresses {
                true => (String::new(), format!("<addrs>{addrs}</addrs>")),
                false => (format!("address='{}'", people.join("~")), String::new()),
            };
            format!(
                "<smses backup_date='{at}'><mms date='7' msg_box='2' {address}><parts>{part}</parts>{addrs}</mms></smses>"
            )
        };
        let hi = "<part ct='text/plain' text='hi'/>";
        let picture = "<part ct='image/png' data='Zm9v'/>";
        let (mobile, home, other) = ("+49 170 5551234", "0170/5551234", "+49 160 5551234");
        let (cy, cy_home) = ("+49305550333", "030 5550333");
        for in_addresses in [false, true] {
            for part in [hi, picture] {
                let come = |older: &[&str], newer: &[&str]| {
                    let older = file(1000, older, in_addresses, part);
                    let newer = file(2000, newer, in_addresses, part);
                    let (_, copied, _) =
                        come(Kind::Messages, &[("a.xml", &older), ("b.xml", &newer)]);
                    copied.count
                };
                assert_eq!(come(&[home], &[mobile]), 1);
                assert_eq!(come(&[mobile], &[other]), 2);
                assert_eq!(come(&[mobile, cy], &[cy_home, home]), 1, "in any order");
                assert_eq!(come(&[mobile, cy], &[other, cy]), 2);
                assert_eq!(come(&[mobile, cy], &[mobile]), 2);
            }
        }
        // The newer backup was made without files. Its message is not missed, but one of somebody
        // else is.
        let lost = "<part ct='image/png'/>";
        for (who, left) in [(home, 0), (other, 1)] {
            let with = file(1000, &[mobile], false, picture);
            let without = file(2000, &[who], false, lost);
            let (_, copied, _) = come(Kind::Messages, &[("a.xml", &with), ("b.xml", &without)]);
            assert_eq!((copied.count, copied.warnings.len()), (1, left), "{who}");
        }
    }

    /// How a message is arranged is neither a word nor a file of it.
    #[test]
    fn a_layout_is_no_content() {
        for kind in [
            "application/smil",
            "application/smil+xml",
            "Application/SMIL",
        ] {
            let layout = format!("<part ct='{kind}' text='&lt;smil/>'/>");
            let of = |more: &str| {
                messages(&format!(
                    "<mms date='1000' msg_box='1' address='5'><parts>{layout}{more}</parts></mms>"
                ))
                .0
            };
            let with_words = of("<part ct='text/plain' text='hi'/>");
            assert_eq!(with_words.count, 1);
            assert!(with_words.warnings.is_empty(), "{:?}", with_words.warnings);
            let alone = of("");
            assert_eq!(alone.count, 0, "{kind}");
            assert_eq!(
                alone.warnings,
                ["left out: 1 message without any text or file"],
                "{kind}"
            );
        }
    }

    /// As many people as a message can have, many times. Each held against each other one took
    /// seconds for every message.
    #[test]
    fn large_groups_take_no_longer_than_small_ones() {
        let all: Vec<String> = (0..1000).map(|p| format!("+1555{p:07}")).collect();
        let all = all.join("~");
        let one =
            |n: usize| format!("<mms date='{n}000' msg_box='1' address='{all}'>{WORDS}</mms>");
        let entries: String = (1..=10).map(one).collect();
        let start = std::time::Instant::now();
        assert_eq!(mms(&entries)[9].thread.len(), 1000);
        let took = start.elapsed();
        assert!(took.as_secs() < 5, "{took:?}");
    }

    #[test]
    fn every_message_is_counted_once() {
        let picture = |data: &str| format!("<parts><part ct='image/png' {data}/></parts>");
        let long = "x".repeat(300 * 1024);
        let entries = [
            "<sms address='5' date='1' type='3' body='draft'/>".into(),
            "<sms address='5' date='2' type='5' body='failed'/>".into(),
            "<sms address='5' date='null' type='1' body='when'/>".into(),
            "<sms address='5' date='3' body='which way'/>".into(),
            "<sms address='null' date='4' type='1' body='who'/>".into(),
            format!("<sms address='5' date='5' type='1' body='{long}'/>"),
            format!("<mms date='6' msg_box='1' m_type='130' address='5'>{WORDS}</mms>"),
            format!("<mms date='7' msg_box='1' m_type='134' address='5'>{WORDS}</mms>"),
            format!("<mms date='8' msg_box='4' m_type='128' address='5'>{WORDS}</mms>"),
            format!("<mms date='9' msg_box='1'>{WORDS}</mms>"),
            format!(
                "<mms date='10' msg_box='1' address='5'>{}</mms>",
                picture("")
            ),
            format!(
                "<mms date='11' msg_box='1' address='5'>{}</mms>",
                picture("data='%%'")
            ),
            "<mms date='12' msg_box='1' address='5'/>".into(),
            format!(
                "<mms date='13' msg_box='1' address='5'>{WORDS}{}</mms>",
                picture("data='%%'")
            ),
        ];
        let (copied, texts, _) = messages(&entries.concat());
        assert_eq!((copied.count, texts.len()), (1, 0));
        let said: Vec<&str> = copied.warnings.iter().map(String::as_str).collect();
        assert_eq!(
            said,
            [
                "left out: 3 messages never sent",
                "left out: 1 picture message never downloaded by the old phone",
                "left out: 1 report about a message that was delivered or read",
                "left out: 2 messages without a date or a type",
                "left out: 2 messages without a number or an address",
                "left out: 1 message too long for Android (over 256 KB of text, or over 1,000 files or people)",
                "left out: 2 messages of files only, and none of them could be copied: not in the backup (it can be made without them), over 64 MB, or damaged",
                "left out: 1 message without any text or file",
                "left out: 1 file of a message with damaged data (the rest of the message comes)",
            ]
        );
    }

    /// Words and layout stand in the part itself. Another part with words beside its file has both.
    #[test]
    fn a_picture_with_words_keeps_its_file() {
        let of = |part: &str| {
            messages(&format!(
                "<mms date='1000' msg_box='1' address='5'><parts>{part}</parts></mms>"
            ))
        };
        let (copied, _, written) = of("<part ct='image/png' text='a caption' data='Zm9v'/>");
        assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);
        assert_eq!(written[1], ("mms/000001/0.png".into(), b"foo".to_vec()));
        let (_, _, written) = of("<part ct='text/plain' text='words' data='d29yZHM='/>");
        assert_eq!(written.len(), 1, "the words are there already");
        // Without the file, or with a damaged one, the words come, and somebody misses the file.
        for (data, why) in [("", "not in the backup"), ("data='%'", "with damaged data")] {
            let (copied, _, _) = of(&format!("<part ct='image/png' text='a caption' {data}/>"));
            assert_eq!(copied.count, 1);
            let said = copied.warnings.concat();
            assert!(
                said.starts_with(&format!("left out: 1 file of a message {why}")),
                "{said}"
            );
        }
    }

    /// An id, a name or a file's name that is longer than any is dropped, and its message comes.
    #[test]
    fn a_long_value_that_nobody_needs_costs_only_itself() {
        let long = "x".repeat(1001);
        let entries = [
            format!(
                "<sms address='5' date='1' type='1' body='a' contact_name='{long}' service_center='{long}'/>"
            ),
            format!(
                "<mms date='2000' msg_box='1' address='5' m_id='{long}' tr_id='{long}' ct_l='{long}'>{WORDS}</mms>"
            ),
            format!(
                "<mms date='3000' msg_box='1' address='5'><part ct='image/png' name='{long}' cid='{long}' data='Zm9v'/></mms>"
            ),
        ];
        let (copied, texts, written) = messages(&entries.concat());
        assert_eq!((copied.count, copied.warnings), (3, Vec::<String>::new()));
        assert_eq!(texts[0]["body"], "a");
        let all = format!("{written:?}");
        assert!(!all.contains("xxxx"));

        // Many names are no words: the text after them comes, and has its own limit.
        let name = "x".repeat(900);
        let parts = format!("<part ct='image/png' name='{name}' data='Zm9v'/>").repeat(300);
        let with = |text: &str| {
            messages(&format!(
                "<mms date='1000' msg_box='1' address='5'>{parts}<part ct='text/plain' cl='t.txt' text='{text}'/></mms>"
            ))
        };
        let (copied, _, _) = with("hello");
        assert_eq!((copied.count, copied.warnings), (1, Vec::<String>::new()));
        let (copied, _, _) = with(&"x".repeat(256 * 1024 + 1));
        assert!(
            copied.warnings[0].contains("over 256 KB of text"),
            "{:?}",
            copied.warnings
        );
    }

    /// What nobody can do without costs the message, and the reason is the true one.
    #[test]
    fn a_long_value_that_a_message_needs_costs_the_message() {
        let long = "1".repeat(1001);
        for (entry, why) in [
            (
                format!("<sms address='5' date='{long}' type='1' body='a'/>"),
                "without a date or a type",
            ),
            (
                format!("<sms address='5' date='1' type='{long}' body='a'/>"),
                "without a date or a type",
            ),
            (
                format!("<sms address='{long}' date='1' type='1' body='a'/>"),
                "without a number or an address",
            ),
            (
                format!("<mms address='5' date='{long}' msg_box='1'>{WORDS}</mms>"),
                "without a date or a type",
            ),
            (
                format!("<mms address='5' date='1' msg_box='1' m_type='{long}'>{WORDS}</mms>"),
                "without a date or a type",
            ),
        ] {
            let (copied, _, _) = messages(&entry);
            assert_eq!(copied.count, 0, "{why}");
            assert_eq!(copied.warnings, [format!("left out: 1 message {why}")]);
        }
    }

    /// Each of them is held against each other one, so a made-up list would take hours.
    #[test]
    fn a_conversation_has_an_end() {
        let people = |n: usize| {
            (10_000..10_000 + n)
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
        };
        let of = |n: usize| {
            let all = people(n).join("~");
            format!("<mms date='1000' msg_box='1' address='{all}'>{WORDS}</mms>")
        };
        let (copied, _, _) = messages(&of(1001));
        assert_eq!(copied.count, 0);
        assert!(copied.warnings[0].contains("over 1,000 files or people"));
        assert_eq!(mms(&of(100))[0].thread.len(), 100);
    }

    /// Two pictures without a word in the same second are two messages; the same one is one.
    #[test]
    fn pictures_of_the_same_second() {
        let of = |data: &str| {
            format!(
                "<mms date='1000' msg_box='2' address='5'><parts><part ct='image/png' data='{data}'/></parts></mms>"
            )
        };
        let entries = [of("Zm9v"), of("Zm9vYmFy"), of("Zm9v")].concat();
        let (copied, _, written) = messages(&entries);
        assert_eq!((copied.count, written.len()), (2, 4));
    }
}
