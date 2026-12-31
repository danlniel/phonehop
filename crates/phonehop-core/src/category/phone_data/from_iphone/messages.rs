//! The messages of an iPhone. A text from one person is an SMS on Android. Groups, files,
//! subjects and e-mail addresses need an MMS.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::rc::Rc;

use serde_json::{Value, json};

use crate::Result;
use crate::category::phone_data::from_iphone::{Counted, database, left_out};
use crate::category::phone_data::messages::{Mms, OWN_NUMBER, Part, RECEIVED, SENT, ending};
use crate::category::phone_data::text_files::{TextFiles, append};
use crate::category::phone_data::{Copied, Count, Row};
use crate::export_dir::shortened;
use crate::format::part_writer::{PartSeriesWriter, append_json_entry};
use crate::iphone::database::{self as db, Database};
use crate::iphone::{IphoneBackup, MEDIA, styled_text};
use crate::plist::{APPLE_EPOCH, unix};

pub const STORE: &str = "Library/SMS/sms.db";
/// The files of one message together. The helper on the phone holds a whole message in memory.
const MOST_IN_FILES: u64 = 64 * 1024 * 1024;
/// The words of one message, with the names of everybody in it. They go to Android in one call,
/// which takes about 1 MB, and there a letter has two bytes.
const MOST_IN_WORDS: u64 = 256 * 1024;
/// So many files and pieces of text in one message. An iPhone sends some 20 at once.
const MOST_PIECES: usize = 1000;
/// What `message.json` says of a person, beside the number.
const BYTES_PER_PERSON: u64 = 128;
const NONE: &str = "this iPhone backup has no messages for the phone; when Messages in iCloud is on, an iPhone may keep them out of its backup: turn it off on the iPhone and make a new backup";
/// The longest e-mail address has 320 letters.
const MOST_IN_AN_ADDRESS: usize = 320;
/// What an iPhone calls a file has some 40 letters. Each message that has the file compares it.
const MOST_IN_A_FILES_ID: usize = 200;
/// Android puts some 20 letters of its own before the name of a file, and takes 255 bytes.
const MOST_IN_A_NAME: usize = 200;
/// Stands in a text for a file, and for a message of an app.
const FILE: char = '\u{fffc}';
const APP: char = '\u{fffd}';
/// UTF-8, as Android's MMS code calls it.
const UTF_8: i64 = 106;
/// Android's numbers for the addresses of an MMS.
const FROM: i64 = 137;
const TO: i64 = 151;
/// The style of a chat that is a group.
const GROUP: i64 = 43;

const MESSAGE: [&str; 19] = [
    "guid",
    "text",
    "attributedBody",
    "subject",
    "handle_id",
    "date",
    "is_from_me",
    "is_read",
    "is_sent",
    "is_delivered",
    "error",
    "item_type",
    "group_action_type",
    "associated_message_type",
    "is_spam",
    "balloon_bundle_id",
    "date_retracted",
    "date_edited",
    "cache_has_attachments",
];

/// The people of a conversation, without the owner of the iPhone.
#[derive(Default)]
struct Chat {
    others: Vec<Rc<str>>,
    /// The name of a group. Android has none; an export can show it.
    name: String,
    is_group: bool,
    /// Of the name and the numbers: each message has them again.
    bytes: u64,
    /// A company that writes through Apple has no number.
    without_number: bool,
}

struct File {
    guid: String,
    /// Its path in the backup and its size there; None: it is not there.
    stored: Option<(String, u64)>,
    mime: String,
    name: String,
    /// The picture of a link, say, which Android makes itself.
    hidden: bool,
}

/// Everything around the messages.
#[derive(Default)]
struct Around {
    people: HashMap<i64, Rc<str>>,
    chats: HashMap<i64, Chat>,
    chat_of: HashMap<i64, i64>,
    deleted: HashSet<i64>,
    files: HashMap<i64, File>,
    files_of: HashMap<i64, Vec<i64>>,
}

/// The backup has it below `Library/SMS`; the iPhone writes `~/Library/SMS/…` or a whole path.
fn place(path: &str) -> Option<String> {
    let at = path.find("Library/SMS/")?;
    Some(path[at..].to_string())
}

/// For files without a usable type: by how their name ends.
fn mime(of_file: &str, name: &str) -> String {
    let is_type = |c: char| c.is_ascii_alphanumeric() || "/.+-_".contains(c);
    // A place on the map is a vCard with a link. Android does not know Apple's name for it.
    if of_file == "text/x-vlocation" {
        return "text/x-vcard".into();
    }
    if of_file.contains('/') && of_file.len() <= 100 && of_file.chars().all(is_type) {
        return of_file.to_lowercase();
    }
    let ending = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
    let known = match ending.as_str() {
        "heic" | "heif" => "image/heic",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mov" => "video/quicktime",
        "mp4" => "video/mp4",
        "3gp" => "video/3gpp",
        "caf" => "audio/x-caf",
        "amr" => "audio/amr",
        "m4a" => "audio/mp4",
        "pdf" => "application/pdf",
        "vcf" => "text/x-vcard",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    };
    known.into()
}

/// A name without folders: Android, and an app on the phone, may save the file under it.
fn plain_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let kept: String = last.chars().filter(|c| !c.is_control()).collect();
    shortened(&kept, MOST_IN_A_NAME).trim_matches('.').into()
}

impl Around {
    /// Without one of its tables, messages would come without their people or files, or none
    /// would come at all, and it would look like all there is.
    fn read(d: &Database, b: &IphoneBackup) -> Result<Around> {
        let mut a = Around::default();
        d.each_of_main("handle", &["id"], |r| {
            let who = r.text("id");
            if (1..=MOST_IN_AN_ADDRESS).contains(&who.len()) {
                a.people.insert(r.id, who.into());
            }
            Ok(())
        })?;
        d.each_of_main("chat", &["display_name", "style"], |r| {
            let chat = Chat {
                name: r.text("display_name"),
                is_group: r.int("style") == Some(GROUP),
                ..Chat::default()
            };
            a.chats.insert(r.id, chat);
            Ok(())
        })?;
        d.each_of_main("chat_handle_join", &["chat_id", "handle_id"], |r| {
            let chat = r.int("chat_id").and_then(|c| a.chats.get_mut(&c));
            let who = r.int("handle_id").and_then(|h| a.people.get(&h));
            if let (Some(chat), Some(who)) = (chat, who) {
                chat.others.push(Rc::clone(who));
            }
            Ok(())
        })?;
        for chat in a.chats.values_mut() {
            // The same people in another order are the same conversation. Somebody can be there
            // twice: for iMessage and for SMS.
            chat.others.sort();
            chat.others.dedup();
            let numbers: u64 = chat.others.iter().map(|o| o.len() as u64).sum();
            chat.bytes = numbers + chat.name.len() as u64;
            chat.without_number = chat.others.iter().any(|o| is_company(o));
        }
        d.each_of_main("chat_message_join", &["chat_id", "message_id"], |r| {
            if let (Some(chat), Some(message)) = (r.int("chat_id"), r.int("message_id")) {
                a.chat_of.insert(message, chat);
            }
            Ok(())
        })?;
        // From iOS 16 on.
        d.each("chat_recoverable_message_join", &["message_id"], |r| {
            a.deleted.extend(r.int("message_id"));
            Ok(())
        })?;
        let wanted = [
            "guid",
            "filename",
            "mime_type",
            "transfer_name",
            "hide_attachment",
        ];
        d.each_of_main("attachment", &wanted, |r| {
            let whole_name = r.text("transfer_name");
            let name = plain_name(&whole_name);
            let stored = place(&r.text("filename")).and_then(|path| {
                let bytes = b.stored_bytes(MEDIA, &path)?;
                Some((path, bytes))
            });
            let guid = r.text("guid");
            let file = File {
                guid: match guid.len() <= MOST_IN_A_FILES_ID {
                    true => guid,
                    false => String::new(),
                },
                stored,
                mime: mime(&r.text("mime_type"), &name),
                hidden: r.int("hide_attachment") == Some(1)
                    || whole_name.ends_with(".pluginPayloadAttachment"),
                name,
            };
            a.files.insert(r.id, file);
            Ok(())
        })?;
        let wanted = ["message_id", "attachment_id"];
        d.each_of_main("message_attachment_join", &wanted, |r| {
            if let (Some(message), Some(file)) = (r.int("message_id"), r.int("attachment_id")) {
                a.files_of.entry(message).or_default().push(file);
            }
            Ok(())
        })?;
        for files in a.files_of.values_mut() {
            let mut seen = HashSet::new();
            files.retain(|id| seen.insert(*id));
        }
        Ok(a)
    }

    /// The files of a message in the order of its text, which has these names for them; then
    /// those that the text does not name. None: the backup knows nothing of that file.
    fn files_in(&self, message: i64, names: &[&str]) -> Vec<Option<&File>> {
        let ids = self.files_of.get(&message).map_or(&[][..], Vec::as_slice);
        let joined: Vec<Option<&File>> = ids.iter().map(|id| self.files.get(id)).collect();
        let known = (0..).zip(&joined).filter_map(|(i, f)| Some((i, (*f)?)));
        let at: HashMap<&str, usize> = known.map(|(i, f)| (f.guid.as_str(), i)).collect();
        let mut used = vec![false; joined.len()];
        let mut files = Vec::new();
        for name in names {
            let i = at
                .get(name)
                .filter(|i| !std::mem::replace(&mut used[**i], true));
            files.push(i.and_then(|i| joined[*i]));
        }
        // One that is only a number is the same as a name without a file.
        let mut nameless = files.iter().filter(|f| f.is_none()).count();
        for (file, _) in joined.iter().zip(used).filter(|(_, used)| !used) {
            if file.is_none() && nameless > 0 {
                nameless -= 1;
            } else {
                files.push(*file);
            }
        }
        files
    }
}

fn is_company(address: &str) -> bool {
    address.starts_with("urn:")
}

/// What was left out, for the user to read. Each message counts once.
#[derive(Default)]
struct Left {
    reactions: u64,
    events: u64,
    unsent: u64,
    taken_back: u64,
    deleted: u64,
    junk: u64,
    of_apps: u64,
    blank: u64,
    /// The backup does not say with whom, or who in a group wrote it.
    of_nobody: u64,
    without_date: u64,
    too_long: u64,
    twice: u64,
    /// They were only files, and none of those comes. These files are not counted as well.
    only_files: u64,
    texts_unread: u64,
    files_gone: u64,
    files_too_large: u64,
    files_unread: u64,
    files_hidden: u64,
}

/// One time through the messages.
#[derive(Default)]
struct Pass {
    left: Left,
    /// The iPhone's own numbers of those that came.
    seen: HashSet<String>,
}

enum Piece<'a> {
    Text(String),
    File {
        file: &'a File,
        path: &'a str,
        bytes: u64,
    },
}

/// A message that goes to the phone.
struct Message<'a> {
    guid: String,
    sent: bool,
    read: bool,
    /// Milliseconds since 1970.
    date: i64,
    /// Who sent it, when it was not the owner.
    from: &'a str,
    others: &'a [Rc<str>],
    group: &'a str,
    /// Of the group's name and the numbers.
    shared_bytes: u64,
    subject: String,
    pieces: Vec<Piece<'a>>,
    is_sms: bool,
}

/// Nanoseconds since 2001; seconds before iOS 11. None: no calendar can show it.
fn millis(date: i64) -> Option<i64> {
    const NANOS: u64 = 1_000_000_000_000;
    let since = match date.unsigned_abs() >= NANOS {
        true => date / 1_000_000,
        false => date * 1000,
    };
    unix(since as f64 / 1000.0)?;
    Some(since + APPLE_EPOCH * 1000)
}

/// The text in pieces, with its files where they were. Those that do not come are counted.
fn pieces<'a>(text: &str, files: &[Option<&'a File>], left: &mut Left) -> Vec<Piece<'a>> {
    let mut room = MOST_IN_FILES;
    let mut piece_of = |file: &Option<&'a File>| {
        let Some(file) = file else {
            left.files_gone += 1;
            return None;
        };
        if file.hidden {
            left.files_hidden += 1;
            return None;
        }
        // Often it is only in iCloud. The rest of the message is worth having.
        let Some((path, bytes)) = &file.stored else {
            left.files_gone += 1;
            return None;
        };
        if *bytes > room {
            left.files_too_large += 1;
            return None;
        }
        room -= bytes;
        Some(Piece::File {
            file,
            path,
            bytes: *bytes,
        })
    };
    let mut all = Vec::new();
    let mut files = files.iter();
    for (i, text) in text.split(FILE).enumerate() {
        // A file stands before each piece but the first.
        if i > 0 {
            all.extend(files.next().and_then(&mut piece_of));
        }
        if !text.trim().is_empty() {
            all.push(Piece::Text(text.into()));
        }
    }
    all.extend(files.filter_map(piece_of));
    all
}

fn message<'a>(r: &db::Row, a: &'a Around, pass: &mut Pass) -> Option<Message<'a>> {
    let left = &mut pass.left;
    let n = |column: &str| r.int(column).unwrap_or(0);
    let out = |why: &mut u64| {
        *why += 1;
        None
    };
    if n("item_type") != 0 || n("group_action_type") != 0 {
        return out(&mut left.events);
    }
    if (2000..4000).contains(&n("associated_message_type")) {
        return out(&mut left.reactions);
    }
    if a.deleted.contains(&r.id) {
        return out(&mut left.deleted);
    }
    if n("is_spam") != 0 {
        return out(&mut left.junk);
    }
    let sent = n("is_from_me") != 0;
    let arrived = n("is_delivered") != 0 || (n("is_sent") != 0 && n("error") == 0);
    if sent && !arrived {
        return out(&mut left.unsent);
    }

    let (styled, plain) = (r.bytes("attributedBody"), r.text("text"));
    let body = styled_text::read(styled);
    let text_unread = body.is_none() && !styled.is_empty() && plain.is_empty();
    let (text, names) = match body {
        Some(b) if b.text.is_empty() => (Cow::from(plain), b.files),
        Some(b) => (b.text, b.files),
        None => (Cow::from(plain), Vec::new()),
    };
    let text = text.replace(APP, "");
    let of_app = !r.text("balloon_bundle_id").is_empty();
    let mut files = a.files_in(r.id, &names);
    // A place in the text without a file. An app's message has one, too, and no file.
    let places = if of_app {
        0
    } else {
        text.matches(FILE).count()
    };
    files.resize(files.len().max(places), None);
    let mut of_files = Left::default();
    let pieces = pieces(&text, &files, &mut of_files);
    let subject = r.text("subject");
    if pieces.is_empty() && subject.trim().is_empty() {
        let lost = of_files.files_gone + of_files.files_too_large > 0;
        let had_files = !of_app && n("cache_has_attachments") != 0;
        return if n("date_retracted") != 0 || (n("date_edited") != 0 && files.is_empty()) {
            out(&mut left.taken_back)
        } else if text_unread {
            out(&mut left.texts_unread)
        } else if lost || had_files {
            out(&mut left.only_files)
        } else if of_app {
            out(&mut left.of_apps)
        } else {
            out(&mut left.blank)
        };
    }

    let from = a.people.get(&n("handle_id"));
    let chat = a.chat_of.get(&r.id).and_then(|c| a.chats.get(c));
    let chat = chat.filter(|c| !c.others.is_empty());
    let (others, shared_bytes, without_number) = match (chat, from) {
        (Some(c), _) => (c.others.as_slice(), c.bytes, c.without_number),
        (None, Some(one)) => (std::slice::from_ref(one), one.len() as u64, is_company(one)),
        (None, None) => return out(&mut left.of_nobody),
    };
    // Those who left a group are not among the others any more.
    let is_group = chat.is_some_and(|c| c.is_group);
    let nobody_knows_who = !sent && from.is_none() && (is_group || others.len() > 1);
    if without_number || nobody_knows_who {
        return out(&mut left.of_nobody);
    }
    let Some(date) = r.int("date").and_then(millis) else {
        return out(&mut left.without_date);
    };
    let guid = r.text("guid");
    let words = (guid.len() + subject.len() + text.len()) as u64;
    let words = words + shared_bytes + others.len() as u64 * BYTES_PER_PERSON;
    if words > MOST_IN_WORDS || pieces.len() > MOST_PIECES {
        return out(&mut left.too_long);
    }
    if !guid.is_empty() && !pass.seen.insert(guid.clone()) {
        return out(&mut left.twice);
    }
    left.texts_unread += u64::from(text_unread);
    left.files_gone += of_files.files_gone;
    left.files_too_large += of_files.files_too_large;
    left.files_hidden += of_files.files_hidden;
    // With a file that is not in this backup it is an MMS all the same: the next backup may have
    // the file, and the message must not come a second time. The same for a group that all
    // but one have left.
    let has_files = files.iter().any(|f| f.is_none_or(|f| !f.hidden));
    let one_number = others.len() == 1 && !others[0].contains('@');
    Some(Message {
        guid,
        sent,
        read: sent || n("is_read") != 0,
        date,
        from: from.map_or(&*others[0], |f| &**f),
        others,
        group: chat.map_or("", |c| c.name.as_str()),
        shared_bytes,
        is_sms: one_number && !is_group && !has_files && subject.is_empty(),
        subject,
        pieces,
    })
}

fn row(columns: Value) -> Row {
    columns.as_object().cloned().unwrap_or_default()
}

impl Message<'_> {
    fn of_box(&self) -> i64 {
        if self.sent { SENT } else { RECEIVED }
    }

    fn sms(&self) -> Value {
        let text = self.pieces.iter().filter_map(|p| match p {
            Piece::Text(t) => Some(t.as_str()),
            Piece::File { .. } => None,
        });
        json!({
            "address": &*self.others[0],
            "date": self.date,
            "type": self.of_box(),
            "read": i64::from(self.read),
            "seen": 1,
            "body": text.collect::<String>(),
        })
    }

    fn addresses(&self) -> Vec<Row> {
        let address =
            |who: &str, kind: i64| row(json!({"address": who, "type": kind, "charset": UTF_8}));
        let from = if self.sent { OWN_NUMBER } else { self.from };
        let mut all = vec![address(from, FROM)];
        let others = self
            .others
            .iter()
            .filter(|o| self.sent || &***o != self.from);
        all.extend(others.map(|o| address(o, TO)));
        if !self.sent {
            all.push(address(OWN_NUMBER, TO));
        }
        all
    }

    fn columns(&self, only_text: bool) -> Row {
        let mut mms = row(json!({
            "date": self.date.div_euclid(1000),
            "msg_box": self.of_box(),
            "read": i64::from(self.read),
            "seen": 1,
            "m_type": if self.sent { 128 } else { 132 },
            "ct_t": "application/vnd.wap.multipart.related",
            "v": 18,
            "text_only": i64::from(only_text),
        }));
        if !self.guid.is_empty() {
            mms.insert("m_id".into(), self.guid.as_str().into());
        }
        if !self.subject.is_empty() {
            // Android keeps it as bytes, each written as a character.
            let bytes: String = self.subject.bytes().map(char::from).collect();
            mms.insert("sub".into(), bytes.into());
            mms.insert("sub_cs".into(), UTF_8.into());
        }
        mms
    }

    /// Writes `message.json` and the files beside it, into `folder`. False: nothing of it could
    /// be read.
    fn write(
        &self,
        b: &IphoneBackup,
        w: &mut PartSeriesWriter,
        folder: &str,
        left: &mut Left,
    ) -> Result<bool> {
        let (mut parts, mut data, mut unread) = (Vec::new(), Vec::new(), 0);
        for piece in &self.pieces {
            let i = parts.len();
            let (columns, file) = match piece {
                Piece::Text(text) => {
                    let columns = json!({
                        "seq": i, "ct": "text/plain", "chset": UTF_8, "cid": format!("<{i}>"),
                        "cl": format!("text_{i}.txt"), "text": text,
                    });
                    (columns, None)
                }
                Piece::File { file, path, bytes } => {
                    b.look_for_a_stop()?;
                    let mut content = Vec::new();
                    let read = b
                        .open_file(MEDIA, path)
                        .and_then(|f| Ok(f.take(*bytes).read_to_end(&mut content)?));
                    if read.is_err() {
                        unread += 1;
                        continue;
                    }
                    let name = format!("{i}.{}", ending(&file.mime));
                    data.push((format!("{folder}/{name}"), content));
                    let columns = json!({
                        "seq": i, "ct": file.mime, "name": file.name, "cid": format!("<{i}>"),
                        "cl": file.name,
                    });
                    (columns, Some(name))
                }
            };
            parts.push(Part {
                columns: row(columns),
                file,
            });
        }
        if parts.is_empty() && self.subject.is_empty() {
            left.only_files += 1;
            return Ok(false);
        }
        left.files_unread += unread;
        let message = Mms {
            mms: self.columns(data.is_empty()),
            thread: self.others.iter().map(|o| o.to_string()).collect(),
            addrs: self.addresses(),
            parts,
            group_name: (!self.group.is_empty()).then(|| self.group.to_string()),
        };
        append_json_entry(w, &format!("{folder}/message.json"), &message)?;
        for (path, content) in data {
            append(w, path, &content)?;
        }
        Ok(true)
    }
}

/// What `copy` will write.
pub fn count(b: &IphoneBackup) -> Result<Counted> {
    let d = database(b, "the messages", STORE)?;
    let around = Around::read(&d, b)?;
    let (mut counted, mut pictures, mut pass) = (Counted::default(), 0, Pass::default());
    d.each_of_main("message", &MESSAGE, |r| {
        if let Some(m) = message(r, &around, &mut pass) {
            counted.all += 1;
            pictures += u64::from(!m.is_sms);
            for piece in &m.pieces {
                if let Piece::File { bytes, .. } = piece {
                    counted.bytes = counted.bytes.saturating_add(*bytes);
                }
            }
        }
        Ok(())
    })?;
    counted.pictures = Some(pictures);
    Ok(counted)
}

pub fn copy(b: &IphoneBackup, w: &mut PartSeriesWriter, count: &mut Count) -> Result<Copied> {
    let d = database(b, "the messages", STORE)?;
    let around = Around::read(&d, b)?;
    let (mut copied, mut pass) = (Copied::default(), Pass::default());
    let mut files = TextFiles::new("sms", "jsonl");
    d.each_of_main("message", &MESSAGE, |r| {
        if let Some(m) = message(r, &around, &mut pass).filter(|m| m.is_sms) {
            d.spend(m.shared_bytes)?;
            files.push(w, &format!("{}\n", m.sms()))?;
            copied.count += 1;
            count(copied.count);
        }
        Ok(())
    })?;
    files.finish(w)?;
    // A second time for the others, so that only one is in memory with its files.
    let (mut folders, mut left, mut again) = (0, pass.left, Pass::default());
    d.each_of_main("message", &MESSAGE, |r| {
        if let Some(m) = message(r, &around, &mut again).filter(|m| !m.is_sms) {
            d.spend(m.shared_bytes)?;
            if m.write(b, w, &format!("mms/{:06}", folders + 1), &mut left)? {
                folders += 1;
                copied.count += 1;
                count(copied.count);
            }
        }
        Ok(())
    })?;
    copied.picture_messages = Some(folders);
    copied
        .warnings
        .extend((copied.count == 0).then(|| NONE.into()));
    copied.warnings.extend(left.notes());
    Ok(copied)
}

impl Left {
    fn notes(&self) -> Vec<String> {
        let messages = ["message", "messages"];
        let files = ["file of a message", "files of messages"];
        let all = [
            left_out(
                self.reactions,
                ["reaction to a message", "reactions to messages"],
                "(Android has no place for them)",
            ),
            left_out(
                self.events,
                ["note in a conversation", "notes in conversations"],
                "(who joined a group, who shares a location)",
            ),
            left_out(self.deleted, messages, "in Recently Deleted"),
            left_out(self.junk, messages, "in Junk"),
            left_out(self.unsent, messages, "that never left the iPhone"),
            left_out(self.taken_back, messages, "that the sender took back"),
            left_out(self.of_apps, messages, "of apps (games, polls, payments)"),
            left_out(self.blank, messages, "without any text or file"),
            left_out(
                self.of_nobody,
                messages,
                "without a number or an address (mostly of companies)",
            ),
            left_out(self.without_date, messages, "without a date"),
            left_out(
                self.too_long,
                messages,
                "too long for Android (over 256 KB of text, or over 1,000 files)",
            ),
            left_out(self.twice, messages, "that the backup has twice"),
            left_out(
                self.only_files,
                messages,
                "of files only, and none of them could be copied: not in the backup (often only in iCloud), over 64 MB, or damaged",
            ),
            left_out(
                self.texts_unread,
                ["text of a message", "texts of messages"],
                "that could not be read",
            ),
            left_out(
                self.files_gone,
                files,
                "(not in the backup, often only in iCloud; the rest of the message was copied)",
            ),
            left_out(
                self.files_too_large,
                files,
                "(over 64 MB with the others of the same message; the rest of the message was copied)",
            ),
            left_out(self.files_unread, files, "that could not be read"),
            left_out(
                self.files_hidden,
                ["hidden file of a message", "hidden files of messages"],
                "(such as the picture of a link; the rest of the message was copied)",
            ),
        ];
        all.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::from_iphone::tests::{written, written_while};
    use crate::iphone::HOME;
    use crate::iphone::test_backup::TestBackup;
    use crate::model::category::CategoryId;

    /// "Grüße 👋🏽 from Ada", and two files around the word "Look", as macOS's `NSArchiver`
    /// writes them.
    const STYLED: &str = "\
        040b73747265616d747970656481e803840140848484194e534d757461626c6541747472696275746564\
        537472696e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085\
        928484840f4e534d757461626c65537472696e67018484084e53537472696e67019584012b194772c3bc\
        c39f6520f09f918bf09f8fbd2066726f6d2041646186840269490113928484840c4e5344696374696f6e\
        617279009584016901928498981d5f5f6b494d4d657373616765506172744174747269627574654e616d\
        658692848484084e534e756d626572008484074e5356616c7565009584012a848401719f00868686";
    const TWO_FILES: &str = "\
        040b73747265616d747970656481e803840140848484194e534d757461626c6541747472696275746564\
        537472696e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085\
        928484840f4e534d757461626c65537472696e67018484084e53537472696e67019584012b0aefbfbc4c\
        6f6f6befbfbc86840269490101928484840c4e5344696374696f6e61727900958401690292849898225f\
        5f6b494d46696c655472616e73666572475549444174747269627574654e616d6586928498980961745f\
        305f4141414186928498981d5f5f6b494d4d657373616765506172744174747269627574654e616d6586\
        92848484084e534e756d626572008484074e5356616c7565009584012a848401719f0086869902049284\
        9a9b01929d92849f9ea19f01868699030192849a9b02929b928498980961745f325f4242424286929d92\
        849f9ea19f02868686";

    const TABLES: &str = "
        CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, text TEXT, attributedBody BLOB, handle_id INTEGER DEFAULT 0, subject TEXT, date INTEGER, is_from_me INTEGER DEFAULT 0, is_read INTEGER DEFAULT 0, is_sent INTEGER DEFAULT 0, is_delivered INTEGER DEFAULT 0, error INTEGER DEFAULT 0, item_type INTEGER DEFAULT 0, associated_message_type INTEGER DEFAULT 0, is_spam INTEGER DEFAULT 0, date_retracted INTEGER, date_edited INTEGER, cache_has_attachments INTEGER DEFAULT 0, balloon_bundle_id TEXT, group_action_type INTEGER DEFAULT 0);
        CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT, service TEXT);
        CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, display_name TEXT, style INTEGER);
        CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, guid TEXT, filename TEXT, mime_type TEXT, transfer_name TEXT, hide_attachment INTEGER DEFAULT 0);
        CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER, PRIMARY KEY (chat_id, message_id));
        CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER, UNIQUE(chat_id, handle_id));
        CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
        CREATE TABLE chat_recoverable_message_join (chat_id INTEGER, message_id INTEGER, delete_date INTEGER, PRIMARY KEY (chat_id, message_id));";

    fn sql() -> String {
        format!("
        {TABLES}
        INSERT INTO handle VALUES (1, '+491701234567', 'iMessage'), (2, 'bo@example.com', 'iMessage'), (3, 'urn:biz:1', 'iMessage');
        INSERT INTO chat (ROWID, guid, display_name) VALUES (1, 'a', ''), (2, 'b', 'Wandern'), (3, 'c', NULL);
        INSERT INTO chat_handle_join VALUES (1, 1), (2, 1), (2, 2), (3, 3);
        INSERT INTO message (ROWID, guid, text, attributedBody, handle_id, date, is_read) VALUES (1, 'G1', NULL, x'{STYLED}', 1, 800000000500000000, 1);
        INSERT INTO message (ROWID, guid, text, handle_id, date, is_from_me, is_sent) VALUES (2, 'G2', 'Ja', 1, 500000000, 1, 1);
        INSERT INTO message (ROWID, guid, attributedBody, handle_id, date, cache_has_attachments) VALUES (3, 'G3', x'{TWO_FILES}', 2, 800000002000000000, 1);
        INSERT INTO message (ROWID, guid, text, handle_id, date, is_from_me, is_sent, subject) VALUES (4, 'G4', 'Bis dann', 0, 800000003000000000, 1, 1, 'Sonntag');
        INSERT INTO message (ROWID, guid, text, handle_id, date, associated_message_type) VALUES (5, 'G5', 'Loved', 1, 800000004000000000, 2000);
        INSERT INTO message (ROWID, guid, text, handle_id, date, is_from_me, error) VALUES (6, 'G6', 'nie', 1, 800000005000000000, 1, 22);
        INSERT INTO message (ROWID, guid, text, handle_id, date) VALUES (7, 'G7', 'weg', 1, 800000006000000000);
        INSERT INTO message (ROWID, guid, text, handle_id, date, date_retracted) VALUES (8, 'G8', NULL, 1, 800000007000000000, 800000008000000000);
        INSERT INTO message (ROWID, guid, text, handle_id, date) VALUES (9, 'G9', char(65533), 1, 800000009000000000);
        INSERT INTO message (ROWID, guid, text, handle_id, date) VALUES (10, 'G10', 'Ihr Paket', 3, 800000010000000000);
        INSERT INTO message (ROWID, guid, text, handle_id, date, is_spam) VALUES (11, 'G11', 'Gewinn', 1, 800000011000000000, 1);
        INSERT INTO message (ROWID, guid, handle_id, date, item_type) VALUES (12, 'G12', 1, 800000012000000000, 2);
        INSERT INTO chat_message_join VALUES (1, 1), (1, 2), (2, 3), (2, 4), (1, 5), (1, 6), (1, 7), (1, 8), (1, 9), (3, 10), (1, 11), (2, 12);
        INSERT INTO chat_recoverable_message_join VALUES (1, 7, 1);
        INSERT INTO attachment VALUES (1, 'at_2_BBBB', '~/Library/SMS/Attachments/b/2.mov', 'video/quicktime', '../IMG_2.MOV', 0), (2, 'at_0_AAAA', '/var/mobile/Library/SMS/Attachments/a/1.heic', NULL, 'IMG_1.HEIC', 0), (3, 'x', '~/Library/SMS/Attachments/c/3', NULL, 'c.pluginPayloadAttachment', 0), (4, 'y', '~/Library/SMS/Attachments/gone.jpg', 'image/jpeg', 'gone.jpg', 0);
        INSERT INTO message_attachment_join VALUES (3, 1), (3, 2), (3, 3), (3, 4);")
    }

    /// Most often they are in iCloud, and nobody would look for them there.
    #[test]
    fn no_messages_at_all_say_where_they_may_be() {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, STORE, TABLES)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, files) = written(CategoryId::Messages, &b, "UTC");
        assert_eq!((copied.count, files.len()), (0, 0));
        assert!(
            copied.warnings[0].contains("Messages in iCloud"),
            "{:?}",
            copied.warnings
        );
    }

    #[test]
    fn messages_as_android_keeps_them() {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .database(HOME, STORE, &sql())
            .file(MEDIA, "Library/SMS/Attachments/a/1.heic", b"one", 1)
            .file(MEDIA, "Library/SMS/Attachments/b/2.mov", b"two", 1)
            .write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let (copied, files) = written(CategoryId::Messages, &b, "UTC");
        let said = count(&b).unwrap();
        assert_eq!(
            (said.all, said.pictures),
            (copied.count, copied.picture_messages),
            "what is said before is what comes"
        );
        assert_eq!(said.bytes, 6);
        assert_eq!((copied.count, copied.picture_messages), (4, Some(2)));
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "sms/0001.jsonl",
                "mms/000001/message.json",
                "mms/000001/0.heic",
                "mms/000001/2.mov",
                "mms/000002/message.json"
            ]
        );
        let texts: Vec<Value> = std::str::from_utf8(&files[0].1)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            texts[0],
            json!({"address": "+491701234567", "date": 1_778_307_200_500_i64, "type": 1, "read": 1, "seen": 1, "body": "Grüße 👋🏽 from Ada"})
        );
        assert_eq!(
            (&texts[1]["date"], &texts[1]["type"]),
            (&1_478_307_200_000_i64.into(), &2.into())
        );

        let group: Value = serde_json::from_slice(&files[1].1).unwrap();
        assert_eq!(
            (
                &group["mms"]["m_id"],
                &group["mms"]["msg_box"],
                &group["mms"]["m_type"]
            ),
            (&"G3".into(), &1.into(), &132.into())
        );
        assert_eq!(
            (&group["mms"]["date"], &group["group_name"]),
            (&1_778_307_202.into(), &"Wandern".into())
        );
        assert_eq!(group["thread"], json!(["+491701234567", "bo@example.com"]));
        let who: Vec<String> = group["addrs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| format!("{} {}", a["type"], a["address"].as_str().unwrap()))
            .collect();
        assert_eq!(
            who,
            [
                "137 bo@example.com",
                "151 +491701234567",
                "151 insert-address-token"
            ]
        );
        let parts: Vec<String> = group["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| format!("{} {} {}", p["ct"].as_str().unwrap(), p["text"], p["name"]))
            .collect();
        assert_eq!(
            parts,
            [
                "image/heic null \"IMG_1.HEIC\"",
                "text/plain \"Look\" null",
                "video/quicktime null \"IMG_2.MOV\""
            ]
        );

        let mine: Value = serde_json::from_slice(&files[4].1).unwrap();
        assert_eq!(
            (&mine["mms"]["sub"], &mine["mms"]["text_only"]),
            (&"Sonntag".into(), &1.into())
        );
        assert_eq!(
            (&mine["addrs"][0]["address"], &mine["addrs"][2]["type"]),
            (&OWN_NUMBER.into(), &TO.into())
        );
        assert_eq!(copied.warnings.len(), 10, "{:?}", copied.warnings);
    }

    #[test]
    fn names_of_files_have_no_folders() {
        assert_eq!(plain_name("../../a\\b/IMG.jpg"), "IMG.jpg");
        assert_eq!(plain_name("a/.."), "");
        assert_eq!(plain_name("a\nb\u{1b}\u{85}.jpg"), "ab.jpg");
        assert_eq!(place("/etc/passwd"), None);
        assert_eq!(mime("", "a.CAF"), "audio/x-caf");
    }

    /// Android calls the file `PART_<milliseconds>_<name>` and takes 255 bytes: a letter can have
    /// four of them. The ending says what kind of file it is.
    #[test]
    fn names_of_files_leave_room_for_androids_own() {
        for letter in ["a", "ж", "照", "👋"] {
            let name = plain_name(&format!("{}.jpg", letter.repeat(300)));
            assert!(name.ends_with(&format!("{letter}.jpg")), "{name}");
            assert!((190..=200).contains(&name.len()), "{}", name.len());
        }
        let hidden = format!("{}.pluginPayloadAttachment", "a".repeat(300));
        let (_tmp, b) = with(&format!(
            "INSERT INTO attachment (transfer_name) VALUES ('{hidden}');"
        ));
        let d = database(&b, "the messages", STORE).unwrap();
        assert!(Around::read(&d, &b).unwrap().files[&1].hidden);
    }

    /// The backup of an iPhone with these rows, and one person and an empty group.
    fn with(rows: &str) -> (tempfile::TempDir, IphoneBackup) {
        with_files(rows, &[], None)
    }

    fn with_files(
        rows: &str,
        files: &[(&str, &[u8])],
        password: Option<&str>,
    ) -> (tempfile::TempDir, IphoneBackup) {
        let tmp = tempfile::tempdir().unwrap();
        let sql = format!(
            "{TABLES} INSERT INTO handle VALUES (1, '110', 'SMS'); INSERT INTO chat (ROWID, display_name) VALUES (1, 'all'); {rows}"
        );
        let mut t = TestBackup::new().database(HOME, STORE, &sql);
        for (name, content) in files {
            t = t.file(MEDIA, &format!("Library/SMS/{name}"), content, 1);
        }
        t.password(password).write(tmp.path());
        let password = password.map(crate::format::Password::new);
        let b = IphoneBackup::open(tmp.path(), password.as_ref(), &Default::default());
        (tmp, b.unwrap())
    }

    /// What comes, and what is said about the rest. `count` has to say the same before.
    fn came(b: &IphoneBackup) -> (Vec<Value>, Vec<String>) {
        let (copied, files) = written(CategoryId::Messages, b, "UTC");
        let said = count(b).unwrap();
        assert_eq!(
            (said.all, said.pictures),
            (copied.count, copied.picture_messages)
        );
        let texts = files.iter().filter(|(n, _)| n.contains(".json"));
        let values = texts.flat_map(|(_, t)| serde_json::Deserializer::from_slice(t).into_iter());
        let all = values.map(|v| v.unwrap()).collect();
        (all, copied.warnings)
    }

    const A_MESSAGE: &str = "INSERT INTO message (guid, text, handle_id, date) ";

    /// Each row of the table comes, or is in one of the numbers.
    #[test]
    fn every_message_is_counted_once() {
        let (_tmp, b) = with(&format!("
            {A_MESSAGE} VALUES ('a', 'hello', 1, 0), ('b', NULL, 1, 0), ('c', 'who?', 0, 0), ('d', 'when?', 1, NULL), ('e', '\u{fffc}', 1, 0);
            INSERT INTO message (guid, attributedBody, handle_id, date) VALUES ('f', x'040b', 1, 0);
            INSERT INTO message (guid, text, handle_id, date, cache_has_attachments) VALUES ('g', NULL, 1, 0, 1);
            INSERT INTO message (guid, text, handle_id, date, balloon_bundle_id) VALUES ('h', '\u{fffd}', 1, 0, 'com.example.game'), ('i', ' \n', 1, 0, NULL), ('j', '', 1, 0, '');"));
        let (all, said) = came(&b);
        assert_eq!(all.len(), 1);
        assert_eq!(
            said,
            [
                "left out: 1 message of apps (games, polls, payments)",
                "left out: 3 messages without any text or file",
                "left out: 1 message without a number or an address (mostly of companies)",
                "left out: 1 message without a date",
                "left out: 2 messages of files only, and none of them could be copied: not in the backup (often only in iCloud), over 64 MB, or damaged",
                "left out: 1 text of a message that could not be read",
            ]
        );
    }

    #[test]
    fn a_message_comes_once() {
        let (_tmp, b) = with(&format!(
            "CREATE TABLE old AS SELECT * FROM message; DROP TABLE message; ALTER TABLE old RENAME TO message;
            INSERT INTO chat (ROWID) VALUES (2); INSERT INTO chat_handle_join VALUES (1, 1), (2, 1);
            {A_MESSAGE} VALUES ('a', 'hello', 1, 5), ('a', 'hello again', 1, 6), ('', 'x', 1, 7), ('', 'y', 1, 8);
            INSERT INTO chat_message_join VALUES (1, 1), (2, 1);"
        ));
        let (all, said) = came(&b);
        let texts: Vec<&str> = all.iter().map(|m| m["body"].as_str().unwrap()).collect();
        assert_eq!(texts, ["hello", "x", "y"]);
        assert_eq!(said, ["left out: 1 message that the backup has twice"]);
    }

    /// It must not put words into the mouth of somebody else in the group. With one other person
    /// it can only be from that one.
    #[test]
    fn a_message_of_a_group_from_nobody_knows_whom_is_left_out() {
        let (_tmp, b) = with(&format!(
            "INSERT INTO handle VALUES (2, '112', 'SMS'); INSERT INTO chat (ROWID, style) VALUES (2, 43), (3, 45);
            INSERT INTO chat_handle_join VALUES (2, 1), (2, 2), (3, 1);
            {A_MESSAGE} VALUES ('nobody', 'a', 0, 1), ('a stranger', 'b', 99, 2), ('known', 'c', 2, 3), ('one to one', 'd', 0, 4);
            INSERT INTO message (guid, text, handle_id, date, is_from_me, is_sent) VALUES ('mine', 'e', 0, 5, 1, 1);
            INSERT INTO chat_message_join VALUES (2, 1), (2, 2), (2, 3), (3, 4), (2, 5);"
        ));
        let (all, said) = came(&b);
        let from: Vec<&str> = all
            .iter()
            .map(|m| m["addrs"][0]["address"].as_str().or(m["address"].as_str()))
            .map(Option::unwrap)
            .collect();
        assert_eq!(from, ["110", "112", OWN_NUMBER]);
        assert_eq!(
            said,
            ["left out: 2 messages without a number or an address (mostly of companies)"]
        );
    }

    /// Only one other person is left in the group. Who wrote before can be one of those who left.
    #[test]
    fn a_message_from_nobody_knows_whom_in_a_group_that_others_left_is_left_out() {
        let (_tmp, b) = with(&format!(
            "INSERT INTO handle VALUES (2, '112', 'SMS'); INSERT INTO chat (ROWID, style) VALUES (2, 43);
            INSERT INTO chat_handle_join VALUES (2, 1);
            {A_MESSAGE} VALUES ('nobody', 'a', 0, 1), ('who left', 'b', 2, 2), ('who stayed', 'c', 1, 3);
            INSERT INTO message (guid, text, handle_id, date, is_from_me, is_sent) VALUES ('mine', 'd', 0, 4, 1, 1);
            INSERT INTO chat_message_join VALUES (2, 1), (2, 2), (2, 3), (2, 4);"
        ));
        let (all, said) = came(&b);
        let from: Vec<&str> = all
            .iter()
            .map(|m| m["addrs"][0]["address"].as_str().unwrap())
            .collect();
        assert_eq!(from, ["112", "110", OWN_NUMBER]);
        assert_eq!(
            said,
            ["left out: 1 message without a number or an address (mostly of companies)"]
        );
    }

    /// The columns say what came of a message, and what is none.
    #[test]
    fn what_an_iphone_notes_about_a_message_counts() {
        let of = |columns: &str, values: &str| {
            let (_tmp, b) = with(&format!(
                "INSERT INTO handle VALUES (2, 'urn:biz:1', 'iMessage');
                INSERT INTO message (guid, text, date, {columns}) VALUES ('a', 'x', 1, {values});"
            ));
            let (all, mut said) = came(&b);
            said.retain(|s| s.starts_with("left out: "));
            assert_eq!(all.len() + said.len(), 1, "{columns}: {values}: {said:?}");
            said.pop().unwrap_or_default()
        };
        // From 3000 on somebody takes the reaction back. 1000 is a sticker on a message.
        for (kind, comes) in [
            (1000, true),
            (2000, false),
            (2999, false),
            (3000, false),
            (3999, false),
            (4000, true),
        ] {
            let said = of("handle_id, associated_message_type", &format!("1, {kind}"));
            assert_eq!(said.is_empty(), comes, "{kind}: {said}");
            assert!(comes || said.contains("1 reaction"), "{kind}: {said}");
        }
        for (sent, delivered, error, comes) in [
            (1, 0, 0, true),
            (1, 0, 22, false),
            (0, 0, 0, false),
            (0, 1, 22, true),
        ] {
            let columns = "handle_id, is_from_me, is_sent, is_delivered, error";
            let said = of(columns, &format!("1, 1, {sent}, {delivered}, {error}"));
            assert_eq!(said.is_empty(), comes, "{sent} {delivered} {error}: {said}");
            assert!(comes || said.contains("never left the iPhone"), "{said}");
        }
        let said = of("handle_id, group_action_type", "1, 1");
        assert!(said.contains("1 note in a conversation"), "{said}");
        // Not in any chat.
        let said = of("handle_id", "2");
        assert!(said.contains("mostly of companies"), "{said}");
    }

    /// Otherwise a newer backup would bring it a second time, in the other form.
    #[test]
    fn what_is_an_mms_stays_one() {
        let (_tmp, b) = with(&format!(
            "INSERT INTO handle VALUES (2, 'bo@example.com', 'iMessage');
            INSERT INTO chat (ROWID, style) VALUES (2, 43), (3, 45), (4, 45); INSERT INTO chat_handle_join VALUES (2, 1), (3, 1), (4, 2);
            {A_MESSAGE} VALUES ('group', 'only one is left', 1, 1), ('file', 'look', 1, 2), ('text', 'hi', 1, 3), ('link', 'https://example.com', 1, 4), ('mail', 'an SMS has a number', 2, 5);
            INSERT INTO chat_message_join VALUES (2, 1), (3, 2), (3, 3), (3, 4), (4, 5);
            INSERT INTO attachment (ROWID, filename, transfer_name) VALUES (1, '~/Library/SMS/only-in-icloud.jpg', 'a.jpg'), (2, '~/Library/SMS/x', 'x.pluginPayloadAttachment');
            INSERT INTO message_attachment_join VALUES (2, 1), (4, 2);"
        ));
        let (all, said) = came(&b);
        let kinds: Vec<bool> = all.iter().map(|m| m.get("mms").is_some()).collect();
        assert_eq!(kinds, [false, false, true, true, true]);
        assert_eq!(all[2]["mms"]["m_id"], "group");
        assert_eq!(all[4]["mms"]["m_id"], "mail");
        assert_eq!(
            said,
            [
                "left out: 1 file of a message (not in the backup, often only in iCloud; the rest of the message was copied)",
                "left out: 1 hidden file of a message (such as the picture of a link; the rest of the message was copied)",
            ]
        );
    }

    /// An iPhone hides some files from the user. The one is hidden by its name, the other by its
    /// mark. Those of a message that does not come are not named beside it.
    #[test]
    fn hidden_files_are_counted() {
        let (_tmp, b) = with_files(
            &format!(
                "{A_MESSAGE} VALUES ('a', 'https://example.com', 1, 1), ('b', 'look', 1, 2), ('c', 'who?', 0, 3);
                INSERT INTO attachment (ROWID, filename, transfer_name, hide_attachment) VALUES (1, '~/Library/SMS/x', 'x.pluginPayloadAttachment', 0), (2, '~/Library/SMS/a.png', 'a.png', 1), (3, '~/Library/SMS/b.png', 'b.png', 0);
                INSERT INTO message_attachment_join VALUES (1, 1), (2, 2), (2, 3), (3, 1);"
            ),
            &[("a.png", b"png"), ("b.png", b"png")],
            None,
        );
        let (all, said) = came(&b);
        assert_eq!(all[0]["body"], "https://example.com");
        assert_eq!(all[1]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(
            said,
            [
                "left out: 1 message without a number or an address (mostly of companies)",
                "left out: 2 hidden files of messages (such as the picture of a link; the rest of the message was copied)",
            ]
        );
    }

    #[test]
    fn a_file_that_is_gone_leaves_the_others_in_their_places() {
        let (_tmp, b) = with_files(
            &format!(
                "{A_MESSAGE} VALUES ('a', '\u{fffc}one\u{fffc}two\u{fffc}\u{fffc}', 1, 1);
                INSERT INTO attachment (ROWID, filename, transfer_name) VALUES (1, '~/Library/SMS/gone.jpg', 'gone.jpg'), (2, '~/Library/SMS/b.png', 'b.png');
                INSERT INTO message_attachment_join VALUES (1, 1), (1, 2), (1, 2), (1, 3);"
            ),
            &[("b.png", b"png")],
            None,
        );
        let (all, said) = came(&b);
        let parts = all[0]["parts"].as_array().unwrap();
        let parts: Vec<&str> = parts
            .iter()
            .map(|p| p["text"].as_str().or(p["name"].as_str()).unwrap())
            .collect();
        assert_eq!(parts, ["one", "b.png", "two"]);
        // Of the first, of the third, which the backup knows only by a number, and of the last.
        assert!(
            said[0].starts_with("left out: 3 files of messages"),
            "{said:?}"
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_costs_only_itself() {
        let rows = format!(
            "{A_MESSAGE} VALUES ('a', 'look', 1, 1), ('b', NULL, 1, 2);
            INSERT INTO attachment (ROWID, filename, transfer_name) VALUES (1, '~/Library/SMS/a.png', 'a.png');
            INSERT INTO message_attachment_join VALUES (1, 1), (2, 1);"
        );
        let content = b"a picture of three blocks, or a little more";
        let (tmp, b) = with_files(&rows, &[("a.png", content)], Some("pw"));
        assert_eq!(count(&b).unwrap().bytes, 2 * 48);
        // The second file of the test's backup.
        let stored = tmp.path().join("07").join(format!("07{:038x}", 1));
        let whole = std::fs::read(&stored).unwrap();
        assert_eq!(whole.len(), 48);
        std::fs::write(&stored, &whole[..30]).unwrap();
        let (copied, files) = written(CategoryId::Messages, &b, "UTC");
        let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["mms/000001/message.json"]);
        assert_eq!(copied.count, 1);
        assert_eq!(
            copied.warnings,
            [
                "left out: 1 message of files only, and none of them could be copied: not in the backup (often only in iCloud), over 64 MB, or damaged",
                "left out: 1 file of a message that could not be read",
            ]
        );
    }

    /// The room was counted with the size that it had.
    #[test]
    fn a_file_that_grows_meanwhile_is_not_read_further() {
        let (tmp, b) = with_files(
            &format!(
                "{A_MESSAGE} VALUES ('a', 'first', 1, 1), ('b', 'look', 1, 2);
                INSERT INTO attachment (ROWID, filename) VALUES (1, '~/Library/SMS/a.png');
                INSERT INTO message_attachment_join VALUES (2, 1);"
            ),
            &[("a.png", b"png")],
            None,
        );
        // The second file of the test's backup.
        let stored = tmp.path().join("07").join(format!("07{:038x}", 1));
        assert_eq!(std::fs::read(&stored).unwrap(), b"png");
        let grow = &mut |n| {
            if n == 1 {
                std::fs::write(&stored, b"png, and more").unwrap();
            }
        };
        let (copied, files) = written_while(CategoryId::Messages, &b, "UTC", grow);
        assert_eq!(copied.count, 2);
        let (_, content) = files.last().unwrap();
        assert_eq!(std::str::from_utf8(content).unwrap(), "png");
    }

    /// One message can have a thousand files.
    #[test]
    fn a_stop_counts_before_each_file() {
        let rows = format!(
            "{A_MESSAGE} VALUES ('a', 'look', 1, 1);
            INSERT INTO attachment (ROWID, filename) VALUES (1, '~/Library/SMS/a.png');
            INSERT INTO message_attachment_join VALUES (1, 1);"
        );
        let (tmp, _) = with_files(&rows, &[("a.png", b"png")], None);
        let stop = crate::stop::StopFlag::default();
        let b = IphoneBackup::open(tmp.path(), None, &stop).unwrap();
        let d = database(&b, "the messages", STORE).unwrap();
        let around = Around::read(&d, &b).unwrap();
        let mut ended = None;
        let _ = d.each_of_main("message", &MESSAGE, |r| {
            let m = message(r, &around, &mut Pass::default()).unwrap();
            stop.stop();
            let to = tempfile::tempdir().unwrap();
            let kind = CategoryId::Messages;
            let spec = crate::test_support::part_spec(to.path(), kind.id(), kind);
            let w = &mut PartSeriesWriter::new(spec);
            ended = Some(m.write(&b, w, "mms/000001", &mut Left::default()));
            Ok(())
        });
        assert!(
            matches!(ended, Some(Err(crate::Error::Stopped))),
            "{ended:?}"
        );
    }

    #[test]
    fn an_empty_styled_text_does_not_hide_the_plain_one() {
        let (string, object) = (
            b"\x92\x84\x84\x84\x08NSString\x01\x94",
            b"\x84\x84\x08NSObject\0\x85",
        );
        let mut empty =
            b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\0"
                .to_vec();
        for piece in [&object[..], string, b"\x84\x01+\0\x86\x86"] {
            empty.extend(piece);
        }
        assert_eq!(styled_text::read(&empty).unwrap().text, "");
        let empty: String = empty.iter().map(|b| format!("{b:02x}")).collect();
        let (_tmp, b) = with(&format!(
            "INSERT INTO message (guid, attributedBody, text, handle_id, date) VALUES ('a', x'{empty}', 'plain', 1, 1);"
        ));
        assert_eq!(came(&b).0[0]["body"], "plain");
    }

    /// Android keeps a subject as bytes, each written as a character.
    #[test]
    fn a_subject_with_any_letter() {
        let (_tmp, b) = with(
            "INSERT INTO message (guid, subject, handle_id, date) VALUES ('a', 'Grüße 👋', 1, 1);",
        );
        let (all, _) = came(&b);
        let bytes = "Grüße 👋".bytes().map(char::from).collect::<String>();
        assert_eq!(all[0]["mms"]["sub"], bytes);
        assert_eq!(all[0]["mms"]["sub_cs"], 106);
    }

    #[test]
    fn times_that_no_calendar_has_are_no_date() {
        for (raw, at) in [
            (0, Some(978_307_200_000)),
            (500_000_000, Some(1_478_307_200_000)),
            (800_000_000_500_000_000, Some(1_778_307_200_500)),
            (999_999_999_999, None),
            (-999_999_999_999, None),
            (i64::MAX, Some(10_201_679_236_854)),
            (i64::MIN, Some(-8_245_064_836_854)),
        ] {
            assert_eq!(millis(raw), at, "{raw}");
        }
    }

    /// A text, a crowd or a heap of pieces that no phone could show, and that would fill the
    /// memory of one.
    #[test]
    fn a_message_too_long_for_android_is_left_out() {
        let long = |bytes: u64| format!("CAST(zeroblob({bytes}) AS TEXT)");
        let numbers = "WITH RECURSIVE r(n) AS (SELECT 2 UNION ALL SELECT n + 1 FROM r LIMIT 10000)";
        let pieces = |n: usize| "\u{fffc}x".repeat(n);
        for (rows, comes) in [
            (
                format!("{A_MESSAGE} SELECT 'a', {}, 1, 1;", long(MOST_IN_WORDS / 2)),
                true,
            ),
            (
                format!("{A_MESSAGE} SELECT 'a', {}, 1, 1;", long(MOST_IN_WORDS)),
                false,
            ),
            (
                format!("{A_MESSAGE} SELECT {}, 'x', 1, 1;", long(MOST_IN_WORDS)),
                false,
            ),
            (
                format!(
                    "INSERT INTO message (guid, subject, handle_id, date) SELECT 'a', {}, 1, 1;",
                    long(MOST_IN_WORDS)
                ),
                false,
            ),
            (
                format!(
                    "UPDATE chat SET display_name = {}; INSERT INTO chat_handle_join VALUES (1, 1); {A_MESSAGE} VALUES ('a', 'x', 1, 1); INSERT INTO chat_message_join VALUES (1, 1);",
                    long(MOST_IN_WORDS)
                ),
                false,
            ),
            (
                format!(
                    "INSERT INTO handle {numbers} SELECT n, n, '' FROM r; INSERT INTO chat_handle_join SELECT 1, ROWID FROM handle; {A_MESSAGE} VALUES ('a', 'x', 1, 1); INSERT INTO chat_message_join VALUES (1, 1);"
                ),
                false,
            ),
            (
                format!("{A_MESSAGE} VALUES ('a', '{}', 1, 1);", pieces(MOST_PIECES)),
                true,
            ),
            (
                format!(
                    "{A_MESSAGE} VALUES ('a', '{}', 1, 1);",
                    pieces(MOST_PIECES + 1)
                ),
                false,
            ),
        ] {
            let (_tmp, b) = with(&rows);
            let (all, said) = came(&b);
            assert_eq!(all.len(), usize::from(comes), "{}", &rows[..90]);
            let is_said = said
                .iter()
                .any(|s| s.contains("1 message too long for Android"));
            assert_eq!(is_said, !comes, "{said:?}");
        }
    }

    /// The helper on the phone holds a whole message in memory.
    #[test]
    fn files_have_room_for_each_message_only() {
        let large = vec![0; MOST_IN_FILES as usize - 2];
        let files: [(&str, &[u8]); 3] = [("a", &large), ("b", b"123"), ("c", b"12")];
        let (_tmp, b) = with_files(
            &format!(
                "{A_MESSAGE} VALUES ('a', 'three', 1, 1), ('b', 'one more', 1, 2);
                INSERT INTO attachment (ROWID, filename) VALUES (1, 'Library/SMS/a'), (2, 'Library/SMS/b'), (3, 'Library/SMS/c');
                INSERT INTO message_attachment_join VALUES (1, 1), (1, 2), (1, 3), (2, 2);"
            ),
            &files,
            None,
        );
        assert_eq!(count(&b).unwrap().bytes, MOST_IN_FILES + 3);
        let (all, said) = came(&b);
        let parts = |i: usize| all[i]["parts"].as_array().unwrap().len();
        assert_eq!((parts(0), parts(1)), (3, 2));
        assert_eq!(
            said,
            [
                "left out: 1 file of a message (over 64 MB with the others of the same message; the rest of the message was copied)"
            ]
        );
    }

    /// Each message has the name of its group again: a small file could fill the disk. A text
    /// has it in the backup, too.
    #[test]
    fn a_long_name_in_many_messages_is_damage() {
        let many = |style: i64, n: u32| {
            let (_tmp, b) = with(&format!(
                "INSERT INTO chat (ROWID, style, display_name) VALUES (2, {style}, CAST(zeroblob(200000) AS TEXT));
                INSERT INTO chat_handle_join VALUES (2, 1);
                WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT {n})
                {A_MESSAGE} SELECT n, 'x', 1, n FROM r;
                INSERT INTO chat_message_join SELECT 2, ROWID FROM message;"
            ));
            let tmp = tempfile::tempdir().unwrap();
            let kind = CategoryId::Messages;
            let spec = crate::test_support::part_spec(tmp.path(), kind.id(), kind);
            copy(&b, &mut PartSeriesWriter::new(spec), &mut |_| {})
        };
        for (style, pictures) in [(GROUP, 3), (45, 0)] {
            let few = many(style, 3).unwrap();
            assert_eq!((few.count, few.picture_messages), (3, Some(pictures)));
            let e = many(style, 400).err().unwrap().to_string();
            assert!(e.contains("the database is damaged"), "{e}");
        }
    }

    /// Else a small file could keep phonehop busy for an hour.
    #[test]
    fn a_long_id_of_a_file_is_none() {
        let id = |bytes: usize| {
            let (_tmp, b) = with(&format!(
                "INSERT INTO attachment (guid) VALUES (CAST(zeroblob({bytes}) AS TEXT));"
            ));
            let d = database(&b, "the messages", STORE).unwrap();
            Around::read(&d, &b).unwrap().files[&1].guid.len()
        };
        assert_eq!(id(MOST_IN_A_FILES_ID), MOST_IN_A_FILES_ID);
        assert_eq!(id(MOST_IN_A_FILES_ID + 1), 0);
    }

    /// The people of each chat are compared with each other: a million times a megabyte would take
    /// many minutes.
    #[test]
    fn a_long_address_is_none() {
        let joins = "DROP TABLE chat_handle_join; CREATE TABLE chat_handle_join (chat_id, handle_id); WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r LIMIT 200000) INSERT INTO chat_handle_join SELECT 1, 2 FROM r;";
        for (bytes, comes) in [
            (MOST_IN_AN_ADDRESS, 1),
            (MOST_IN_AN_ADDRESS + 1, 0),
            (1_000_000, 0),
        ] {
            let (_tmp, b) = with(&format!(
                "INSERT INTO handle SELECT 2, CAST(zeroblob({bytes}) AS TEXT), ''; {joins} {A_MESSAGE} VALUES ('a', 'x', 2, 1); INSERT INTO chat_message_join VALUES (1, 1);"
            ));
            let started = std::time::Instant::now();
            assert_eq!(count(&b).unwrap().all, comes, "{bytes}");
            assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
        }
    }

    #[test]
    fn a_type_is_one_or_goes_by_the_name() {
        assert_eq!(mime("Image/PNG", "a.jpg"), "image/png");
        assert_eq!(mime("image", "a.jpg"), "image/jpeg");
        assert_eq!(mime("", "a.txt"), "text/plain");
        assert_eq!(mime("text/x-vlocation", "CL.loc.vcf"), "text/x-vcard");
        assert_eq!(mime("a/\n", "a"), "application/octet-stream");
        assert_eq!(
            mime(&format!("a/{}", "b".repeat(100)), "a.heif"),
            "image/heic"
        );
    }
}
