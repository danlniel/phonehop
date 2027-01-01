//! SMS and MMS. Android 10 or newer.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::category::phone_data::helper::{
    Helper, Lines, NO_MESSAGES, READ_RESTRICTED, Send, WRITE_SMS,
};
use crate::category::phone_data::people::{People, Reading};
use crate::category::phone_data::text_files::{
    TextFiles, append, each_file, is_ours, read_all, read_text,
};
use crate::category::phone_data::{Copied, Count, Restored, Row, Sims, keep, keys, number, text};
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{PartSeriesWriter, append_json_entry};
use crate::model::category::CategoryId;
use crate::stop::StopFlag;
use crate::{Error, Result};

const SMS: &[&str] = &[
    "address",
    "date",
    "date_sent",
    "type",
    "read",
    "seen",
    "status",
    "subject",
    "body",
    "service_center",
    "protocol",
    "reply_path_present",
    "locked",
    "error_code",
    "sub_id",
];
const MMS: &[&str] = &[
    "date",
    "date_sent",
    "msg_box",
    "read",
    "seen",
    "sub",
    "sub_cs",
    "ct_t",
    "ct_l",
    "m_type",
    "m_id",
    "m_cls",
    "m_size",
    "tr_id",
    "v",
    "pri",
    "rr",
    "d_rpt",
    "st",
    "resp_st",
    "retr_st",
    "exp",
    "locked",
    "sub_id",
    "text_only",
];
const ADDRESS: &[&str] = &["address", "type", "charset"];
const PART: &[&str] = &[
    "seq", "ct", "name", "chset", "cd", "fn", "cid", "cl", "ctt_s", "ctt_t", "text",
];

/// The boxes of a message, the same numbers for SMS (`type`) and MMS (`msg_box`). The others
/// hold drafts and what was never sent.
pub(super) const RECEIVED: i64 = 1;
pub(super) const SENT: i64 = 2;
/// An MMS that was announced and never downloaded: its address works for the old SIM only.
pub(super) const NOT_DOWNLOADED: i64 = 130;
/// Stands for the phone's own number in an MMS.
pub(super) const OWN_NUMBER: &str = "insert-address-token";
/// Android keeps a part of these types as text and makes no file for it. One that has a file
/// goes to the phone under another type, or the whole message would be refused.
const TEXT_IN_THE_ROW: [&str; 2] = [PLAIN, "application/smil"];
pub(super) const PLAIN: &str = "text/plain";
/// What Android says about an attachment when the app op is missing.
const NOT_ALLOWED: &str = "App op not allowed";
/// The first Android that hides some messages from other apps.
const RESTRICTS_MESSAGES: u32 = 37;

/// The files of a picture message, by their names in the backup.
type Files = BTreeMap<String, Vec<u8>>;

/// `message.json` of a picture message.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Mms {
    pub(super) mms: Row,
    /// The others in the conversation.
    #[serde(default)]
    pub(super) thread: Vec<String>,
    #[serde(default)]
    pub(super) addrs: Vec<Row>,
    #[serde(default)]
    pub(super) parts: Vec<Part>,
    /// What an iPhone calls the group. Android has no place for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) group_name: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Part {
    #[serde(flatten)]
    pub(super) columns: Row,
    /// The name of the file beside `message.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) file: Option<String>,
}

/// The kind of a part without what stands behind it: `Text/Plain; charset=utf-8` is `text/plain`.
pub(super) fn bare_kind(kind: &str) -> String {
    let bare = kind.split(';').next().unwrap_or_default();
    bare.trim().to_ascii_lowercase()
}

/// How the parts of a message are arranged. Nobody wrote it, and nobody is to read it.
pub(super) fn is_layout(bare_kind: &str) -> bool {
    matches!(bare_kind, "application/smil" | "application/smil+xml")
}

/// Android's messages app shows words only when their kind is exactly this one. The words are
/// Unicode, so a character set that the old kind named says nothing about them.
fn as_plain_words(part: &mut Row) {
    if bare_kind(&text(part, "ct")) == PLAIN {
        part.insert("ct".into(), PLAIN.into());
    }
}

/// Endings for the files of a backup that somebody unpacks. Never from the sender's name.
pub(super) fn ending(kind: &str) -> &str {
    match kind {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" | "image/heif" => "heic",
        "video/mp4" => "mp4",
        "video/3gpp" => "3gp",
        "video/quicktime" => "mov",
        "audio/amr" => "amr",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/x-caf" => "caf",
        "text/x-vcard" | "text/vcard" => "vcf",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        _ => "bin",
    }
}

/// Every ending that `ending` gives.
pub(super) const ENDINGS: [&str; 15] = [
    "jpg", "png", "gif", "webp", "heic", "mp4", "3gp", "mov", "amr", "m4a", "caf", "vcf", "pdf",
    "txt", "bin",
];

/// What a text is known by, beside its number.
fn sms_key(row: &Row) -> String {
    let (date, of_box) = (text(row, "date"), number(row, "type"));
    format!("{date}|{of_box}|{}", text(row, "body"))
}

fn who(row: &Row) -> Vec<String> {
    vec![text(row, "address")]
}

/// What a picture message is known by.
struct MmsKey {
    id: Option<String>,
    who: Vec<String>,
    content: String,
}

/// The messages that the phone has.
#[derive(Default)]
struct OnPhone {
    sms: keys::Entries<()>,
    ids: HashSet<String>,
    /// What is in the picture messages, and whether each has an id.
    contents: keys::Entries<bool>,
}

impl OnPhone {
    fn add(&mut self, key: MmsKey) {
        self.contents.add(&key.content, key.who, key.id.is_some());
        self.ids.extend(key.id);
    }

    /// Two ids tell two messages apart, however alike they are: photos that somebody picked
    /// together are messages of the same second without a word. What is in them counts only
    /// when one of the two has no id.
    fn has(&self, key: &MmsKey) -> bool {
        let mut alike = self.contents.with(&key.content, key.who.clone());
        match &key.id {
            Some(id) => self.ids.contains(id) || alike.any(|has_id| !has_id),
            None => alike.next().is_some(),
        }
    }
}

/// Android shows adb's shell only messages that were received or sent. If a phone has others all
/// the same, they stay behind: the new one must not send an old text, and it would not show
/// phonehop that it has them, so every restore would bring them again.
fn is_settled(row: &Row, of_box: &str) -> bool {
    matches!(number(row, of_box), RECEIVED | SENT)
}

fn never_sent(n: u64) -> Option<String> {
    (n > 0).then(|| format!("{n} message(s) were never sent, so they were left out"))
}

/// On Android 17 a phone may refuse to show restricted messages. Then they stay behind.
fn show_restricted(helper: &Helper) -> Result<Option<String>> {
    if helper.dev().info().sdk < RESTRICTS_MESSAGES {
        return Ok(None);
    }
    match helper.allow(READ_RESTRICTED) {
        Err(e @ Error::DeviceGone(_)) => Err(e),
        Err(_) => Ok(Some(
            "messages that only the messaging app may see were left out".into(),
        )),
        Ok(()) => Ok(None),
    }
}

pub fn backup(helper: &Helper, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let mut copied = Copied::default();
    copied.warnings.extend(show_restricted(helper)?);
    let mut files = TextFiles::new("sms", "jsonl");
    let (mut sims, mut folders) = (Sims::default(), 0);
    let (mut unsent, mut not_loaded, mut unread) = (0, 0, 0);
    helper.export(CategoryId::Messages, true, |lines| {
        while let Some(line) = lines.line()? {
            if sims.take(&line) {
                continue;
            }
            if let Some(row) = line.get("sms") {
                let row = keep(row, SMS);
                if !is_settled(&row, "type") {
                    unsent += 1;
                    continue;
                }
                files.push(w, &format!("{}\n", Value::Object(row)))?;
            } else {
                files.finish(w)?; // the texts come first
                let (message, data) = read_mms(&line, lines, &mut unread)?;
                if !is_settled(&message.mms, "msg_box") {
                    unsent += 1;
                    continue;
                }
                if number(&message.mms, "m_type") == NOT_DOWNLOADED {
                    not_loaded += 1;
                    continue;
                }
                folders += 1;
                let folder = format!("mms/{folders:06}");
                append_json_entry(w, &format!("{folder}/message.json"), &message)?;
                for (name, data) in data {
                    append(w, format!("{folder}/{name}"), &data)?;
                }
            }
            copied.count += 1;
            count(copied.count);
        }
        Ok(())
    })?;
    files.finish(w)?;
    if copied.count > 0 {
        sims.write(w)?;
    }
    copied.picture_messages = Some(folders);
    copied.warnings.extend(never_sent(unsent));
    if not_loaded > 0 {
        copied.warnings.push(format!("{not_loaded} picture message(s) were never downloaded by the old phone, so they are left out"));
    }
    if unread > 0 {
        copied.warnings.push(format!("{unread} attachment(s) could not be read from the phone; their messages are there without them"));
    }
    Ok(copied)
}

/// One picture message with its files, by their names in the backup.
fn read_mms(line: &Value, lines: &mut Lines, unread: &mut u64) -> Result<(Mms, Files)> {
    let rows = |name: &str| line[name].as_array().cloned().unwrap_or_default();
    let mut message = Mms {
        mms: keep(&line["mms"], MMS),
        thread: rows("thread")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        addrs: rows("addrs").iter().map(|a| keep(a, ADDRESS)).collect(),
        parts: Vec::new(),
        group_name: None,
    };
    let mut files = BTreeMap::new();
    for _ in 0..line["files"].as_u64().unwrap_or(0) {
        let part = lines.line()?.unwrap_or_default();
        if let Some(n) = part["bytes"].as_u64() {
            files.insert(part["part"].as_u64().unwrap_or(0), lines.bytes(n)?);
        }
    }
    let mut data = Files::new();
    for (i, row) in (0u64..).zip(rows("parts")) {
        let columns = keep(&row, PART);
        let file = files.remove(&i).map(|bytes| {
            let name = format!("{i}.{}", ending(&text(&columns, "ct")));
            data.insert(name.clone(), bytes);
            name
        });
        // A file that could not be read: an empty attachment helps nobody.
        if file.is_none() && row.get("_data").is_some() && !columns.contains_key("text") {
            *unread += 1;
        } else {
            message.parts.push(Part { columns, file });
        }
    }
    Ok((message, data))
}

fn on_phone(helper: &Helper) -> Result<OnPhone> {
    let mut there = OnPhone::default();
    helper.export(CategoryId::Messages, false, |lines| {
        while let Some(line) = lines.line()? {
            if let Some(row) = line["sms"].as_object() {
                there.sms.add(&sms_key(row), who(row), ());
            } else if line.get("mms").is_some() {
                let (m, _) = read_mms(&line, lines, &mut 0)?;
                there.add(m.key());
            }
        }
        Ok(())
    })?;
    Ok(there)
}

impl Mms {
    fn key(&self) -> MmsKey {
        let who: Vec<String> = self.addrs.iter().map(|a| text(a, "address")).collect();
        let texts = self.parts.iter().map(|p| text(&p.columns, "text"));
        let of_box = number(&self.mms, "msg_box");
        let id = text(&self.mms, "m_id");
        MmsKey {
            // The helper writes the addresses last: a message without them may be half of one.
            id: (!id.is_empty() && !who.is_empty()).then(|| format!("{of_box}|{id}")),
            who,
            content: format!(
                "{}|{of_box}|{}",
                text(&self.mms, "date"),
                texts.collect::<String>()
            ),
        }
    }

    /// Sends the message as the helper takes it.
    fn send(mut self, mut files: Files, send: &mut Send, people: &People) -> Result<()> {
        // Google Messages does not show a message that says it came over RCS.
        if let Some(rest) = text(&self.mms, "tr_id").strip_prefix("proto:") {
            self.mms
                .insert("tr_id".into(), format!("phonehop-{rest}").into());
        }
        for_any_sim(&mut self.mms);
        self.group_name = None;
        self.thread = people.of(&self);
        let mut data = Vec::new();
        for (i, part) in self.parts.iter_mut().enumerate() {
            if let Some(name) = part.file.take() {
                if TEXT_IN_THE_ROW.contains(&text(&part.columns, "ct").as_str()) {
                    let any = "application/octet-stream";
                    part.columns.insert("ct".into(), any.into());
                }
                let bytes = files.remove(&name);
                data.push((
                    i,
                    bytes.ok_or_else(|| {
                        Error::Format(format!("{name} of a message is not in the backup"))
                    })?,
                ));
            } else if part.columns.contains_key("text") {
                as_plain_words(&mut part.columns);
            }
        }
        let mut line = serde_json::to_value(&self)?;
        line["files"] = data.len().into();
        send(&line, &[])?;
        for (i, bytes) in data {
            send(&json!({"part": i, "bytes": bytes.len()}), &bytes)?;
        }
        Ok(())
    }
}

/// -1 is Android's own word for "of no SIM that is here". `restricted`: Android 17 hides a
/// message without it from other apps. The helper drops a column that the phone does not have.
fn for_any_sim(row: &mut Row) {
    row.insert("sub_id".into(), (-1).into());
    row.insert("restricted".into(), 0.into());
}

/// Counts and sends what the phone does not have.
struct Sender<'a, 'b> {
    there: OnPhone,
    people: People,
    r: Restored,
    seen: u64,
    sent: u64,
    unsent: u64,
    count: &'a mut Count<'b>,
}

impl Sender<'_, '_> {
    /// Whether this one goes to the phone. `there`: the phone has it.
    fn wants(&mut self, row: &Row, of_box: &str, there: bool) -> bool {
        self.seen += 1;
        (self.count)(self.seen);
        if !is_settled(row, of_box) {
            self.unsent += 1;
            return false;
        }
        self.sent += u64::from(!there);
        self.r.already += u64::from(there);
        !there
    }

    fn mms(&mut self, message: Option<Mms>, files: &mut Files, send: &mut Send) -> Result<()> {
        let files = std::mem::take(files);
        let Some(m) = message else {
            return Ok(());
        };
        let there = self.there.has(&m.key());
        match self.wants(&m.mms, "msg_box", there) {
            true => m.send(files, send, &self.people),
            false => Ok(()),
        }
    }
}

/// Android lists some conversations under nobody, such as an RCS group under its own name. Who
/// is in them takes a reading of the whole backup first.
fn people_of(series: &SeriesReader) -> Result<People> {
    let mut reading = Reading::default();
    each_file(series, |name, file| reading.file(name, file))?;
    reading.end(&StopFlag::default())
}

pub fn restore(helper: &Helper, series: &SeriesReader, count: &mut Count) -> Result<Restored> {
    show_restricted(helper)?;
    let people = people_of(series)?;
    let there = on_phone(helper)?;
    helper.allow(WRITE_SMS)?;
    let mut s = Sender {
        there,
        people,
        r: Restored::default(),
        seen: 0,
        sent: 0,
        unsent: 0,
        count,
    };
    let answer = helper.import(CategoryId::Messages, |send| {
        // The files of a message follow it, so it is sent when the next one begins.
        let (mut open, mut files): (Option<Mms>, _) = (None, BTreeMap::new());
        each_file(series, |name, file: &mut dyn Read| {
            if is_ours(name, "sms", "jsonl") {
                for line in read_text(file)?.lines() {
                    let mut row = keep(&serde_json::from_str(line)?, SMS);
                    let there = s.there.sms.has(&sms_key(&row), who(&row));
                    if s.wants(&row, "type", there) {
                        for_any_sim(&mut row);
                        send(&json!({ "sms": row }), &[])?;
                    }
                }
            } else if name.ends_with("/message.json") {
                s.mms(open.take(), &mut files, send)?;
                open = Some(serde_json::from_slice(&read_all(file)?)?);
            } else if let Some((_, name)) =
                name.strip_prefix("mms/").and_then(|n| n.split_once('/'))
            {
                files.insert(name.to_string(), read_all(file)?);
            }
            Ok(())
        })?;
        s.mms(open.take(), &mut files, send)
    })?;
    // Android says "done" to a shell without the app op and writes no text. For a picture it
    // says why.
    let ignored = answer.failed < s.sent || answer.why.iter().any(|w| w.contains(NOT_ALLOWED));
    if s.sent > 0 && answer.written == 0 && ignored {
        return Err(Error::Phone(NO_MESSAGES.into()));
    }
    s.r.notes.extend(never_sent(s.unsent));
    Ok(s.r.answered(s.sent, answer))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::category::phone_data::tests;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::format::PartInfo;
    use crate::test_support::{ADA, BO, OWN, OwnerFrom, phone_with_a_former_sim, rcs_group_phone};

    fn back_up(dev: &FakeDevice, dir: &Path) -> (Copied, Vec<PartInfo>) {
        tests::back_up(dev, dir, CategoryId::Messages, |h, w| {
            backup(h, w, &mut |_| {})
        })
    }

    fn put_back(dev: &FakeDevice, dir: &Path, parts: &[PartInfo]) -> Result<Restored> {
        tests::put_back(dev, dir, parts, |h, s| restore(h, s, &mut |_| {}))
    }

    fn sms(number: &str, date: u64, kind: u64, body: &str) -> Value {
        json!({
            "_id": date, "thread_id": 5, "address": number, "date": date, "type": kind, "read": 1,
            "seen": 1, "body": body, "sub_id": 1, "creator": "com.example.sms",
        })
    }

    fn mms(
        id: &str,
        date: u64,
        box_: u64,
        text: &str,
        picture: &[u8],
    ) -> (Value, BTreeMap<usize, Vec<u8>>) {
        let line = json!({
            "mms": {"_id": 7, "thread_id": 5, "date": date, "msg_box": box_, "m_type": 132, "m_id": id, "tr_id": "proto:abc", "sub_id": 1},
            "thread": ["+491705551234"],
            "addrs": [{"_id": 1, "msg_id": 7, "address": "+491705551234", "type": 137, "charset": 106}],
            "parts": [
                {"_id": 1, "mid": 7, "seq": 0, "ct": "text/plain", "text": text},
                {"_id": 2, "mid": 7, "seq": 1, "ct": "image/jpeg", "name": "../../p.jpg", "_data": "/data/x/p"},
            ],
        });
        (line, BTreeMap::from([(1, picture.to_vec())]))
    }

    /// Three texts and two picture messages, and what Android shows only to the messaging app.
    fn old_phone() -> FakeDevice {
        let dev = FakeDevice::android(34);
        let mut sent = mms("id-2", 21, 2, "sent", b"jpeg-2");
        sent.0["mms"].as_object_mut().unwrap().remove("m_id");
        let mut not_loaded = mms("id-3", 22, 1, "", b"");
        not_loaded.0["mms"]["m_type"] = json!(130);
        let waiting = mms("id-4", 23, 4, "waiting", b"jpeg-4");
        dev.set_phone_data(PhoneData {
            sms: vec![
                sms("+491705551234", 10, 1, "hello 👋"),
                sms("+491705551234", 11, 6, "still to be sent"),
                sms("+491705551234", 12, 3, "a draft"),
                sms("+491705551234", 13, 2, "an answer"),
                sms("Bank", 14, 1, "code"),
            ],
            mms: vec![
                mms("id-1", 20, 1, "look", b"jpeg-1"),
                sent,
                not_loaded,
                waiting,
            ],
            ..PhoneData::default()
        });
        dev
    }

    #[test]
    fn messages_come_back_once_with_their_pictures() {
        let tmp = tempfile::tempdir().unwrap();
        let (copied, parts) = back_up(&old_phone(), tmp.path());
        assert_eq!((copied.count, copied.warnings.len()), (5, 0));

        let new = FakeDevice::android(34);
        let r = put_back(&new, tmp.path(), &parts).unwrap();
        assert_eq!((r.added, r.already, r.failed), (5, 0, 0));
        let data = new.phone_data();
        assert_eq!(data.sms[0]["body"], "hello 👋");
        assert_eq!(
            (&data.sms[1]["type"], &data.mms[1].0["mms"]["msg_box"]),
            (&json!(2), &json!(2))
        );
        for gone in ["_id", "thread_id", "creator"] {
            assert!(
                data.sms[0].get(gone).is_none() && data.mms[0].0["mms"].get(gone).is_none(),
                "{gone}"
            );
        }
        assert_eq!(
            (&data.sms[0]["sub_id"], &data.sms[0]["restricted"]),
            (&json!(-1), &json!(0))
        );
        assert_eq!(data.mms[0].1[&1], b"jpeg-1");
        assert_eq!(data.mms[0].0["thread"], json!(["+491705551234"]));
        assert_eq!(
            data.mms[0].0["mms"]["tr_id"], "phonehop-abc",
            "Google Messages hides proto:"
        );
        assert_eq!(
            data.mms[0].0["parts"][1]["name"], "../../p.jpg",
            "only a name for Android"
        );

        let r = put_back(&new, tmp.path(), &parts).unwrap();
        assert_eq!((r.added, r.already), (0, 5));
    }

    /// Android shows unsent messages only to the messaging app. If a phone shows them all the
    /// same, they stay behind: the next one would hide them, and get them again every time.
    #[test]
    fn unsent_messages_are_left_out_and_said() {
        let tmp = tempfile::tempdir().unwrap();
        let old = old_phone();
        old.shows_all_messages();
        let (copied, _) = back_up(&old, tmp.path());
        assert_eq!(copied.count, 5);
        let said = copied.warnings.join("\n");
        assert!(said.contains("3 message(s) were never sent"), "{said}");
        assert!(
            said.contains("1 picture message(s) were never downloaded"),
            "{said}"
        );
    }

    /// From another phonehop, maybe. The new phone must not send an old text.
    #[test]
    fn an_unsent_message_in_a_backup_is_not_restored() {
        let tmp = tempfile::tempdir().unwrap();
        let unsent = [
            sms("110", 1, 6, "a"),
            sms("110", 2, 4, "b"),
            sms("110", 3, 1, "c"),
        ];
        let lines: String = unsent.iter().map(|m| format!("{m}\n")).collect();
        let waiting = Mms {
            mms: keep(&mms("id", 1, 4, "a", b"").0["mms"], MMS),
            ..Mms::default()
        };
        let (_, parts) = tests::back_up(
            &FakeDevice::android(34),
            tmp.path(),
            CategoryId::Messages,
            |_, w| {
                append(w, "sms/0001.jsonl".into(), lines.as_bytes())?;
                append_json_entry(w, "mms/000001/message.json", &waiting)?;
                Ok(Copied::default())
            },
        );
        let new = FakeDevice::android(34);
        let r = put_back(&new, tmp.path(), &parts).unwrap();
        assert_eq!((r.added, r.already, r.failed), (1, 0, 0));
        assert!(
            r.notes[0].contains("3 message(s) were never sent"),
            "{:?}",
            r.notes
        );
        let data = new.phone_data();
        assert_eq!((data.sms.len(), data.mms.len()), (1, 0));
    }

    #[test]
    fn a_phone_that_ignores_the_writes_is_told_apart_from_success() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(&old_phone(), tmp.path());
        let new = FakeDevice::android(34);
        new.refuses_app_ops();
        let e = put_back(&new, tmp.path(), &parts).unwrap_err().to_string();
        assert!(e.contains("doesn't let phonehop write messages"), "{e}");
        assert!(new.phone_data().sms.is_empty());
    }

    /// The phone was lost before the addresses, which the helper writes last.
    #[test]
    fn half_a_picture_message_does_not_count_as_there() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(&old_phone(), tmp.path());
        let new = FakeDevice::android(34);
        let mut half = mms("id-1", 20, 1, "look", b"jpeg-1");
        half.0["addrs"] = json!([]);
        new.set_phone_data(PhoneData {
            mms: vec![half],
            ..PhoneData::default()
        });
        let r = put_back(&new, tmp.path(), &parts).unwrap();
        assert_eq!((r.added, r.already), (5, 0));
    }

    /// A picture message with this id and nothing but a picture. None: it has no id.
    fn only_a_picture(id: Option<&str>) -> (Value, BTreeMap<usize, Vec<u8>>) {
        let mut m = mms(id.unwrap_or_default(), 20, 1, "", b"jpeg");
        m.0["parts"].as_array_mut().unwrap().remove(0);
        m.1 = BTreeMap::from([(0, b"jpeg".to_vec())]);
        if id.is_none() {
            m.0["mms"].as_object_mut().unwrap().remove("m_id");
        }
        m
    }

    /// Photos that somebody picked together leave one by one within a second, without a word:
    /// all that tells them apart is their id. Without one on either side, what is in them has to
    /// do.
    #[test]
    fn pictures_of_the_same_second_are_told_apart_by_their_ids() {
        for (there, in_backup, added) in [
            (&[Some("a")][..], &[Some("a"), Some("b"), Some("c")][..], 2),
            (&[Some("b")], &[Some("a"), Some("b")], 1),
            (&[None], &[Some("a")], 0),
            (&[Some("a")], &[None], 0),
            (&[None], &[None], 0),
            // One of them has no id, and could be any of them.
            (&[Some("a"), None], &[Some("b")], 0),
            (&[], &[Some("a"), None], 2),
        ] {
            let phone_with = |ids: &[Option<&str>]| {
                let dev = FakeDevice::android(34);
                dev.set_phone_data(PhoneData {
                    mms: ids.iter().map(|id| only_a_picture(*id)).collect(),
                    ..PhoneData::default()
                });
                dev
            };
            let tmp = tempfile::tempdir().unwrap();
            let (_, parts) = back_up(&phone_with(in_backup), tmp.path());
            let new = phone_with(there);
            let all = in_backup.len() as u64;
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!(
                (r.added, r.already),
                (added, all - added),
                "{there:?} {in_backup:?}"
            );
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!((r.added, r.already), (0, all), "again: {in_backup:?}");
        }
    }

    /// A text to two people at once has the same time and the same words.
    #[test]
    fn a_message_with_another_area_code_is_another_message() {
        for (there, same) in [("+49 30 5551234", false), ("089 5551234", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let phone = |number: &str| {
                let (mut picture, files) = mms("", 20, 1, "look", b"jpeg");
                picture["addrs"][0]["address"] = json!(number);
                picture["thread"][0] = json!(number);
                let dev = FakeDevice::android(34);
                dev.set_phone_data(PhoneData {
                    sms: vec![sms(number, 10, 2, "hello")],
                    mms: vec![(picture, files)],
                    ..PhoneData::default()
                });
                dev
            };
            let (_, parts) = back_up(&phone("+49 89 5551234"), tmp.path());
            let new = phone(there);
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!((r.already == 2, r.added == 2), (same, !same), "{there}");
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!((r.added, r.already), (0, 2), "{there}");
        }
    }

    /// Nothing says who it is from, so it looks like half of one. The same one is there all the
    /// same, and must not come again with every restore.
    #[test]
    fn a_picture_message_without_addresses_comes_once() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = only_a_picture(Some("a"));
        m.0["addrs"] = json!([]);
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            mms: vec![m],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let new = FakeDevice::android(34);
        for added in [1, 0] {
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!((r.added, r.already), (added, 1 - added));
        }
    }

    /// Android keeps these two types as text and makes no file for them: the whole message would
    /// be refused.
    #[test]
    fn a_file_of_text_comes_as_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = mms("id-1", 20, 1, "look", b"some notes");
        let file = |kind: &str| json!({"ct": kind, "name": "a.txt", "cl": "a.txt", "_data": "/x"});
        let words = m.0["parts"][0].clone();
        m.0["parts"] = json!([words, file("text/plain"), file("application/smil")]);
        m.1.insert(2, b"some notes".to_vec());
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            mms: vec![m],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let new = FakeDevice::android(34);
        let r = put_back(&new, tmp.path(), &parts).unwrap();
        assert_eq!((r.added, r.failed), (1, 0), "{:?}", r.why);
        let (there, files) = &new.phone_data().mms[0];
        assert_eq!(there["parts"][0]["ct"], "text/plain", "its words stay text");
        for i in [1, 2] {
            let part = &there["parts"][i];
            assert_eq!(part["ct"], "application/octet-stream");
            assert_eq!(
                (&part["name"], &part["cl"]),
                (&json!("a.txt"), &json!("a.txt"))
            );
            assert_eq!(files[&i], b"some notes");
        }
    }

    /// Android's messages app looks for exactly `text/plain`: under any other spelling the words
    /// would be on the phone, and nobody would see them.
    #[test]
    fn words_come_under_the_kind_that_is_shown() {
        let tmp = tempfile::tempdir().unwrap();
        // The words are Unicode, whatever the kind says. Android's app turns them into bytes and
        // back with `chset`: one that lacks a letter would make a `?` of it.
        let kinds = [
            ("text/plain", None),
            ("TEXT/PLAIN", None),
            ("text/plain; charset=us-ascii", None),
            ("Text/Plain;format=flowed; Charset=\"ISO-8859-1\"", None),
            ("text/plain;charset=us-ascii", Some(106)),
        ];
        let hi = "Grüße 😀";
        let words = kinds.map(|(kind, charset)| json!({"ct": kind, "chset": charset, "text": hi}));
        let mut m = mms("id-1", 20, 1, "", b"some notes");
        m.0["mms"].as_object_mut().unwrap().remove("m_id");
        let others = [
            json!({"ct": "text/html; charset=utf-8", "text": "<b>hi</b>"}),
            json!({"ct": "TEXT/PLAIN", "name": "a.txt", "_data": "/x"}),
        ];
        m.0["parts"] = words.iter().chain(&others).cloned().collect();
        let file = m.1.remove(&1).unwrap();
        m.1.insert(kinds.len() + 1, file);
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            mms: vec![m],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let new = FakeDevice::android(34);
        for added in [1, 0] {
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!((r.added, r.already), (added, 1 - added), "{:?}", r.why);
        }
        let there = &new.phone_data().mms[0].0["parts"];
        for (part, (kind, charset)) in there.as_array().unwrap().iter().zip(kinds) {
            assert_eq!(
                (&part["ct"], &part["text"]),
                (&json!("text/plain"), &json!(hi)),
                "{kind}"
            );
            assert_eq!(part["chset"].as_i64(), charset, "{kind}");
        }
        assert_eq!(there[kinds.len()]["ct"], "text/html; charset=utf-8");
        assert_eq!(
            there[kinds.len() + 1]["ct"],
            "TEXT/PLAIN",
            "a file stays one"
        );
    }

    /// The names in the backup come from phonehop, not from whoever sent the picture.
    #[test]
    fn a_picture_message_is_a_folder_with_its_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(&old_phone(), tmp.path());
        let mut names = Vec::new();
        each_file(&SeriesReader::new(tmp.path(), &parts, None), |name, _| {
            names.push(name.to_string());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            names,
            [
                "sms/0001.jsonl",
                "mms/000001/message.json",
                "mms/000001/1.jpg",
                "mms/000002/message.json",
                "mms/000002/1.jpg",
            ]
        );
    }

    /// A file that Android cannot give is left out and counted. The text of the message stays.
    #[test]
    fn an_attachment_that_cannot_be_read_is_left_out_and_said() {
        let tmp = tempfile::tempdir().unwrap();
        let mut lost = mms("id-1", 20, 1, "look", b"");
        lost.0["parts"].as_array_mut().unwrap().push(json!(
            {"_id": 3, "seq": 2, "ct": "text/html", "_data": "/data/x/h", "text": "<b>look</b>"}
        ));
        lost.1.clear();
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            mms: vec![lost],
            ..PhoneData::default()
        });
        let (copied, parts) = back_up(&old, tmp.path());
        assert_eq!(copied.count, 1);
        assert!(
            copied.warnings[0].starts_with("1 attachment(s)"),
            "{:?}",
            copied.warnings
        );

        let new = FakeDevice::android(34);
        assert_eq!(put_back(&new, tmp.path(), &parts).unwrap().added, 1);
        let back = &new.phone_data().mms[0].0["parts"];
        let kinds: Vec<&Value> = back.as_array().unwrap().iter().map(|p| &p["ct"]).collect();
        assert_eq!(kinds, ["text/plain", "text/html"]);
    }

    /// One picture message of the old phone: its box, its conversation and its addresses (type
    /// 137 is the sender).
    fn picture(id: &str, of_box: u64, thread: &[&str], addrs: &[(&str, u64)]) -> Picture {
        let (mut line, files) = mms(id, 20, of_box, id, b"jpeg");
        line["thread"] = json!(thread);
        let addrs = addrs
            .iter()
            .map(|(who, kind)| json!({"address": who, "type": kind}));
        line["addrs"] = addrs.collect();
        (line, files)
    }

    /// A picture message of the fake phone, and the files of its parts.
    type Picture = (Value, BTreeMap<usize, Vec<u8>>);

    /// The conversations of the picture messages that the new phone gets, in their order.
    fn restored_conversations(old: &FakeDevice) -> Vec<Value> {
        let data = old.phone_data();
        let all = (data.mms.len() + data.sms.len()) as u64;
        let tmp = tempfile::tempdir().unwrap();
        let (_, parts) = back_up(old, tmp.path());
        let new = FakeDevice::android(34);
        for added in [all, 0] {
            let r = put_back(&new, tmp.path(), &parts).unwrap();
            assert_eq!((r.added, r.already), (added, all - added), "{:?}", r.why);
        }
        let data = new.phone_data();
        data.mms.iter().map(|(m, _)| m["thread"].clone()).collect()
    }

    fn phone_with(data: PhoneData) -> FakeDevice {
        let dev = FakeDevice::android(34);
        dev.set_phone_data(data);
        dev
    }

    fn restored_conversation(thread: &[&str], addrs: &[(&str, u64)]) -> Value {
        let mms = vec![picture("id-1", 1, thread, addrs)];
        let old = phone_with(PhoneData {
            mms,
            ..PhoneData::default()
        });
        restored_conversations(&old).remove(0)
    }

    const GROUP: &str = "abc123@rcs.google.com";

    /// Google Messages writes an RCS group's own name as the only one in its conversation. On
    /// the new phone that name is nobody: an answer there would reach none of the people.
    #[test]
    fn an_rcs_group_comes_back_with_its_people() {
        let people = [(ADA, 137), (BO, 151), (OWN_NUMBER, 151)];
        assert_eq!(restored_conversation(&[GROUP], &people), json!([ADA, BO]));
        let sent = [(OWN_NUMBER, 137), (ADA, 151), (BO, 151), (GROUP, 151)];
        assert_eq!(restored_conversation(&[GROUP], &sent), json!([ADA, BO]));
        // A company, a chat with one person, and a group of picture messages stay as they are.
        let shop = "x@bot.rcs.google.com";
        let from_the_shop = [(shop, 137), (OWN_NUMBER, 151)];
        assert_eq!(
            restored_conversation(&[shop], &from_the_shop),
            json!([shop])
        );
        assert_eq!(restored_conversation(&[ADA], &people), json!([ADA]));
        assert_eq!(restored_conversation(&[BO, ADA], &people), json!([BO, ADA]));
    }

    /// Android keeps a received message with the phone's own number among its receivers, and a
    /// sent one with only the people. Both come into one conversation: of the group's people
    /// when the backup tells the owner, and with the owner when nothing does.
    #[test]
    fn an_rcs_group_is_one_conversation_of_its_people() {
        for (owner, people) in [
            (OwnerFrom::Sim, json!([ADA, BO])),
            (OwnerFrom::Group, json!([ADA, BO])),
            (OwnerFrom::Nothing, json!([ADA, OWN, BO])),
        ] {
            let threads = restored_conversations(&rcs_group_phone(owner));
            assert_eq!(threads[..2], [people.clone(), people], "{owner:?}");
        }
    }

    /// Android also lists the SIMs that are in the phone no more, and the number of one can be
    /// somebody else's by now. Bo has it and writes to the phone alone, so Bo stays in the group.
    #[test]
    fn who_has_the_number_of_a_former_sim_stays_in_the_group() {
        for slot in [Some(-1), None] {
            let threads = restored_conversations(&phone_with_a_former_sim(slot));
            assert_eq!(threads, [json!([ADA, BO]), json!([ADA, BO])], "{slot:?}");
        }
    }

    /// A group is older than the phone's SIM, and some of its messages went to the number that the
    /// owner had before.
    #[test]
    fn the_number_that_the_owner_had_before_is_nobody_in_a_group() {
        let before = "+4930555998";
        let old = rcs_group_phone(OwnerFrom::Sim);
        let mut data = old.phone_data();
        data.sims
            .push(json!({"_id": 2, "sim_id": -1, "number": before}));
        let people = [(ADA, 137), (before, 151), (BO, 151)];
        data.mms.push(picture("old", 1, &[GROUP], &people));
        old.set_phone_data(data);
        let group = json!([ADA, BO]);
        assert_eq!(restored_conversations(&old), vec![group; 3]);
    }

    /// A message of Ada's lists Bo and not the owner, so Bo looks like the owner. Bo writes to
    /// the phone alone, and stays in the group.
    #[test]
    fn who_writes_to_the_phone_alone_is_never_taken_for_its_owner() {
        let of_ada = picture("a", 1, &[ADA], &[(ADA, 137), (BO, 151)]);
        let received = picture("r", 1, &[GROUP], &[(ADA, 137), (BO, 151)]);
        let threads = |sms: Vec<Value>| {
            restored_conversations(&phone_with(PhoneData {
                sms,
                mms: vec![of_ada.clone(), received.clone()],
                ..PhoneData::default()
            }))
        };
        assert_eq!(threads(vec![sms(BO, 10, 1, "hi")])[1], json!([ADA, BO]));
        assert_eq!(threads(vec![])[1], json!([ADA]), "as the files of the app");
    }

    /// Android leaves the only one in the To of a message out of its conversation, as if that were
    /// the owner, also when it is Cy and the owner is in the Cc. Cy wrote in the group, so Cy is
    /// not the owner.
    #[test]
    fn who_wrote_to_the_phone_is_never_taken_for_its_owner() {
        let cy = "+4930555003";
        let to_cy = [(ADA, 137), (cy, 151), (BO, 130), (OWN, 130)];
        let of_cy = [(cy, 137), (OWN, 151), (ADA, 151), (BO, 151)];
        let old = rcs_group_phone(OwnerFrom::Sim);
        let mut data = old.phone_data();
        data.mms.push(picture("c", 1, &[GROUP], &of_cy));
        data.mms.push(picture("cc", 1, &[ADA, BO], &to_cy));
        old.set_phone_data(data);
        let (group, others) = (json!([ADA, BO, cy]), json!([ADA, BO]));
        let all = [group.clone(), group.clone(), group, others];
        assert_eq!(restored_conversations(&old), all);
    }

    /// The same for the number of a former SIM: Bo has it now, and writes only in the group.
    #[test]
    fn who_wrote_in_a_group_stays_there_with_the_number_of_a_former_sim() {
        let old = phone_with_a_former_sim(Some(-1));
        let mut data = old.phone_data();
        data.sms.clear();
        let of_bo = [(BO, 137), (OWN, 151), (ADA, 151)];
        data.mms.push(picture("b", 1, &[GROUP], &of_bo));
        old.set_phone_data(data);
        assert_eq!(restored_conversations(&old), vec![json!([ADA, BO]); 3]);
    }

    /// Android needs somebody for the conversation. That is no reason to blame the whole phone.
    #[test]
    fn a_message_that_android_refuses_is_one_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let mut nobody = mms("id-1", 20, 1, "look", b"jpeg-1");
        nobody.0["thread"] = json!([]);
        nobody.0["addrs"][0]["address"] = json!("insert-address-token");
        let old = FakeDevice::android(34);
        old.set_phone_data(PhoneData {
            mms: vec![nobody],
            ..PhoneData::default()
        });
        let (_, parts) = back_up(&old, tmp.path());
        let r = put_back(&FakeDevice::android(34), tmp.path(), &parts).unwrap();
        assert_eq!((r.added, r.failed), (0, 1));
        assert!(r.why[0].contains("thread ID"), "{:?}", r.why);
    }

    /// The app op is there, and the phone still writes nothing.
    #[test]
    fn a_phone_that_says_yes_and_writes_nothing_is_no_success() {
        let only_sms = PhoneData {
            sms: vec![sms("110", 1, 1, "a")],
            ..PhoneData::default()
        };
        let only_mms = PhoneData {
            mms: vec![mms("id", 1, 1, "a", b"p")],
            ..PhoneData::default()
        };
        for data in [only_sms, only_mms] {
            let tmp = tempfile::tempdir().unwrap();
            let old = FakeDevice::android(34);
            old.set_phone_data(data);
            let (_, parts) = back_up(&old, tmp.path());
            let new = FakeDevice::android(34);
            new.ignores_messages();
            let e = put_back(&new, tmp.path(), &parts).unwrap_err().to_string();
            assert!(e.contains("doesn't let phonehop write messages"), "{e}");
        }
    }

    const RESTRICTED: &str = "READ_RESTRICTED_MESSAGES";

    /// Android 17 lets adb's shell see them from the start: nothing to change, nothing to undo.
    #[test]
    fn restricted_messages_that_the_shell_may_see_need_no_change() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(37);
        let sms = vec![sms("110", 1, 1, "a")];
        dev.set_phone_data(PhoneData {
            sms,
            ..PhoneData::default()
        });
        let (copied, _) = back_up(&dev, tmp.path());
        assert_eq!((copied.count, copied.warnings.len()), (1, 0));
        assert!(
            !dev.log().iter().any(|l| l.starts_with("appops set")),
            "{:?}",
            dev.log()
        );
    }

    #[test]
    fn restricted_messages_that_the_shell_may_not_see_need_its_app_op() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(37);
        let hidden = || PhoneData {
            ops: BTreeMap::from([(RESTRICTED.into(), "ignore".into())]),
            ..PhoneData::default()
        };
        dev.set_phone_data(hidden());
        let (copied, _) = back_up(&dev, tmp.path());
        assert!(copied.warnings.is_empty());
        let log = dev.log();
        let sets = log.iter().filter_map(|l| l.strip_prefix("appops set "));
        let modes: Vec<&str> = sets.map(|l| l.split(' ').nth(2).unwrap()).collect();
        assert_eq!(modes, ["allow", "ignore"], "and back to what it was");
        assert_eq!(dev.phone_data().op(RESTRICTED), "ignore");

        let tmp = tempfile::tempdir().unwrap();
        dev.set_phone_data(hidden());
        dev.refuses_app_ops();
        let (copied, _) = back_up(&dev, tmp.path());
        assert!(
            copied.warnings[0].contains("only the messaging app"),
            "{:?}",
            copied.warnings
        );
    }

    /// An export gives an attachment only an ending of this list.
    #[test]
    fn the_list_of_endings_is_whole() {
        for kind in [
            "image/jpeg",
            "image/png",
            "image/gif",
            "image/webp",
            "video/mp4",
            "video/3gpp",
            "audio/amr",
            "audio/mp4",
            "text/x-vcard",
            "text/plain",
            "text/html",
        ] {
            assert!(ENDINGS.contains(&ending(kind)), "{kind}");
        }
        assert_eq!(ending("application/pdf"), "pdf");
        assert_eq!(ending("text/plain"), "txt");
        assert!(ENDINGS.contains(&"pdf"));
    }
}
