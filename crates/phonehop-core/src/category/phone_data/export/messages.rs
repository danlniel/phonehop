//! Messages as pages: an index, and the pages of each conversation.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::io::Write;

use crate::Result;
use crate::category::phone_data::export::Pages;
use crate::category::phone_data::export::page::{link, page};
use crate::category::phone_data::messages::{ENDINGS, Mms, RECEIVED, bare_kind, is_layout};
use crate::category::phone_data::people::{People, Reading, is_person};
use crate::category::phone_data::text_files::{each_sound_file, is_ours, read_all, read_text};
use crate::category::phone_data::{Count, Row, keys, number, text};
use crate::export_dir::{ExportDir, Exported, OpenFile, safe_name};
use crate::format::part_reader::SeriesReader;
use crate::html::{escape, text_of_html};
use crate::model::clean::{clean, seen};
use crate::stop::StopFlag;

/// More on one page makes a browser slow.
const PER_PAGE: usize = 5000;
/// Of the names in a group, so many letters go into the name of its page.
const TITLE: usize = 80;
/// The address of an MMS with this type is its sender's.
const SENDER: i64 = 137;
const FOLDER: &str = "Messages/";

struct Message {
    /// Seconds since 1970.
    date: i64,
    sent: bool,
    /// Who wrote it, where that is not plain from the conversation.
    from: String,
    text: String,
    /// Its text was HTML with nothing in it but markup.
    formatting_only: bool,
    files: Vec<Attachment>,
}

struct Attachment {
    /// In the backup.
    name: String,
    /// Beside the pages; None when it did not come.
    path: Option<String>,
}

struct Conversation {
    /// The numbers of the others.
    members: Vec<String>,
    /// What an iPhone called the group last, and when.
    name: Option<(i64, String)>,
    messages: Vec<Message>,
}

impl Conversation {
    fn title(&self, pages: &Pages) -> String {
        if let Some((_, name)) = &self.name {
            return name.clone();
        }
        let names: Vec<String> = self.members.iter().map(|m| pages.names.who(m)).collect();
        match names.is_empty() {
            true => "Unknown".into(),
            false => names.join(", "),
        }
    }
}

#[derive(Default)]
struct Conversations {
    all: Vec<Conversation>,
    /// Those with the same last digits.
    alike: HashMap<String, Vec<usize>>,
    /// Who is in a conversation that the phone listed under nobody.
    people: People,
}

/// Two texts, each on its own lines.
fn joined(texts: impl IntoIterator<Item = String>) -> String {
    let texts: Vec<String> = texts.into_iter().filter(|t| !t.is_empty()).collect();
    texts.join("\n")
}

/// Android keeps the subject of an MMS as bytes, each written as a character.
fn subject(mms: &Row) -> String {
    let raw = text(mms, "sub");
    let bytes: Option<Vec<u8>> = raw.chars().map(|c| u8::try_from(c).ok()).collect();
    bytes.and_then(|b| String::from_utf8(b).ok()).unwrap_or(raw)
}

impl Conversations {
    /// Where the message went: the conversation, and its place there.
    fn add(&mut self, mut members: Vec<String>, message: Message) -> (usize, usize) {
        members.sort_by_cached_key(|m| keys::number(m));
        let digits: Vec<String> = members.iter().map(|m| keys::number(m)).collect();
        let alike = self.alike.entry(digits.join(",")).or_default();
        // A number with few digits fits several people: it goes to the one that fits best.
        let fit = |c: &Conversation| -> Option<usize> {
            let fits = c.members.iter().zip(&members).map(|(a, b)| keys::fit(a, b));
            fits.sum::<Option<usize>>()
                .filter(|_| c.members.len() == members.len())
        };
        let mut found: Option<(usize, usize)> = None;
        for &i in alike.iter() {
            let f = fit(&self.all[i]);
            if let Some(f) = f.filter(|f| found.is_none_or(|(best, _)| *f > best)) {
                found = Some((f, i));
            }
        }
        let at = match found {
            Some((_, at)) => {
                // Each keeps its spelling with the most digits, so that a short one does not let
                // a second person in.
                let kept = self.all[at].members.iter_mut().zip(&members);
                for (kept, new) in kept {
                    if keys::length(new) > keys::length(kept) {
                        kept.clone_from(new);
                    }
                }
                at
            }
            None => {
                alike.push(self.all.len());
                self.all.push(Conversation {
                    members,
                    name: None,
                    messages: Vec::new(),
                });
                self.all.len() - 1
            }
        };
        let messages = &mut self.all[at].messages;
        messages.push(message);
        (at, messages.len() - 1)
    }

    fn sms(&mut self, row: &Row) {
        let message = Message {
            date: number(row, "date").div_euclid(1000),
            sent: number(row, "type") != RECEIVED,
            from: String::new(),
            text: joined([text(row, "subject"), text(row, "body")]),
            formatting_only: false,
            files: Vec::new(),
        };
        self.add(vec![text(row, "address")], message);
    }

    fn mms(&mut self, m: &Mms) -> (usize, usize) {
        let members = self.people.of(m);
        let sender = m.addrs.iter().find(|a| number(a, "type") == SENDER);
        let sender = sender.map(|a| text(a, "address")).filter(|a| is_person(a));
        let parts = || {
            m.parts.iter().map(|p| {
                let kind = bare_kind(&text(&p.columns, "ct"));
                (kind, text(&p.columns, "text"))
            })
        };
        // Some gateways send the text of a mail as HTML. When it comes as plain text too, that
        // is the same text, unless the plain one is blank.
        let is_html = parts().any(|(kind, _)| kind == "text/html");
        let is_plain = parts().any(|(kind, t)| kind == "text/plain" && !t.trim().is_empty());
        let words = parts().filter_map(|(kind, words)| match kind.as_str() {
            kind if is_layout(kind) => None,
            "text/html" => (!is_plain).then(|| text_of_html(&words)),
            _ if is_html && words.trim().is_empty() => None,
            // Also words beside a picture.
            _ => Some(words),
        });
        let text = joined([subject(&m.mms)].into_iter().chain(words));
        let files: Vec<Attachment> = m
            .parts
            .iter()
            .filter_map(|p| p.file.clone())
            .map(|name| Attachment { name, path: None })
            .collect();
        let message = Message {
            date: number(&m.mms, "date"),
            sent: number(&m.mms, "msg_box") != RECEIVED,
            from: sender.unwrap_or_default(),
            formatting_only: is_html && text.is_empty() && files.is_empty(),
            text,
            files,
        };
        let date = message.date;
        let at = self.add(members, message);
        let name = m.group_name.as_ref().filter(|n| !n.trim().is_empty());
        let c = &mut self.all[at.0];
        // A group that all but one have left stands beside the texts of that one person.
        let is_newer = c.name.as_ref().is_none_or(|(d, _)| *d <= date);
        if let Some(name) = name.filter(|_| c.members.len() > 1 && is_newer) {
            c.name = Some((date, name.clone()));
        }
        at
    }
}

/// A backup may come from anybody: `1.html` would open as a page.
fn safe_ending(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ending)) if ENDINGS.contains(&ending) => name.into(),
        _ => format!("{name}.bin"),
    }
}

fn beside_the_pages(path: &str) -> String {
    path.strip_prefix(FOLDER).unwrap_or(path).into()
}

fn attachment(file: &Attachment) -> String {
    let Some(path) = &file.path else {
        return "<p class=\"note\">An attachment is not in the backup.</p>".into();
    };
    let to = link(path);
    let is_picture = ["jpg", "png", "gif", "webp"]
        .iter()
        .any(|e| path.ends_with(&format!(".{e}")));
    let shown = match is_picture {
        true => format!("<img src=\"{to}\" alt=\"Picture\" loading=\"lazy\">"),
        false => escape(path.rsplit('/').next().unwrap_or(path)),
    };
    format!("<a href=\"{to}\">{shown}</a>")
}

fn message_item(m: &Message, c: &Conversation, pages: &Pages) -> String {
    let from = match c.members.as_slice() {
        // Others may have left this group: what they wrote before is still theirs.
        [one] if m.from.is_empty() || keys::fit(&m.from, one).is_some() => one,
        _ => &m.from,
    };
    let (class, who) = match m.sent {
        true => ("out", "You".to_string()),
        false => (
            "in",
            format!("<bdi>{}</bdi>", escape(&pages.names.who(from))),
        ),
    };
    let mut item = format!(
        "<li class=\"{class}\"><p class=\"when\">{} {who}</p>",
        pages.zone.clock(m.date)
    );
    if !m.text.is_empty() {
        item.push_str(&format!("<p dir=\"auto\">{}</p>", escape(&m.text)));
    }
    if m.formatting_only {
        item.push_str("<p class=\"note\">This message held only formatting, and no text.</p>");
    }
    item.extend(m.files.iter().map(attachment));
    item.push_str("</li>\n");
    item
}

/// `nav`: the links to the other pages of a long conversation, as HTML.
fn conversation_page(c: &Conversation, messages: &[Message], nav: &str, pages: &Pages) -> String {
    let title = c.title(pages);
    let mut body = format!(
        "<p><a href=\"index.html\">All conversations</a></p>\n<h1><bdi>{}</bdi></h1>\n<p class=\"note\"><bdi>{}</bdi>. Times: {}.</p>\n{nav}",
        escape(&title),
        escape(&c.members.join(", ")),
        escape(pages.zone.name())
    );
    let mut day = String::new();
    for m in messages {
        let of_message = pages.zone.day(m.date);
        if of_message != day {
            if !day.is_empty() {
                body.push_str("</ol>\n");
            }
            body.push_str(&format!("<h2>{of_message}</h2>\n<ol>\n"));
            day = of_message;
        }
        body.push_str(&message_item(m, c, pages));
    }
    if !day.is_empty() {
        body.push_str("</ol>\n");
    }
    page(&title, &body)
}

fn days(messages: &[Message], pages: &Pages) -> String {
    let day = |m: Option<&Message>| m.map_or(String::new(), |m| pages.zone.day(m.date));
    let (first, last) = (day(messages.first()), day(messages.last()));
    match first == last {
        true => first,
        false => format!("{first} to {last}"),
    }
}

/// The pages of a conversation, each with the days it covers.
fn navigation(names: &[String], days: &[String], here: usize) -> String {
    if names.len() < 2 {
        return String::new();
    }
    let mut nav = String::from("<ul>\n");
    for (n, (name, days)) in names.iter().zip(days).enumerate() {
        let label = format!("Page {}: {days}", n + 1);
        nav.push_str(&match n == here {
            true => format!("<li><b>{label}</b></li>\n"),
            false => format!("<li><a href=\"{}\">{label}</a></li>\n", link(name)),
        });
    }
    nav.push_str("</ul>\n");
    nav
}

/// Writes the pages of a conversation. Gives its latest date and its row in the index, which
/// also shows the numbers when `with_numbers`.
fn write_pages(
    c: &Conversation,
    out: &mut ExportDir,
    pages: &Pages,
    with_numbers: bool,
    stop: &StopFlag,
) -> Result<(i64, String)> {
    let title = c.title(pages);
    let name = safe_name(&title.chars().take(TITLE).collect::<String>());
    let chunks: Vec<&[Message]> = c.messages.chunks(PER_PAGE).collect();
    // All at once, because each links to the others: 200,000 messages are 40 files.
    let mut files: Vec<OpenFile> = Vec::new();
    for n in 1..=chunks.len() {
        files.push(out.begin(&match n {
            1 => format!("{FOLDER}{name}.html"),
            n => format!("{FOLDER}{name} - page {n}.html"),
        })?);
    }
    let names: Vec<String> = files.iter().map(|f| beside_the_pages(f.path())).collect();
    let of_days: Vec<String> = chunks.iter().map(|m| days(m, pages)).collect();
    for (here, (mut file, messages)) in files.into_iter().zip(chunks).enumerate() {
        stop.look()?;
        let nav = navigation(&names, &of_days, here);
        file.write_all(conversation_page(c, messages, &nav, pages).as_bytes())?;
        out.finish(file, None)?;
    }
    let numbers = c.members.join(", ");
    let numbers = match with_numbers && !numbers.trim().is_empty() {
        true => format!(
            " <span class=\"note\"><bdi>{}</bdi></span>",
            escape(&clean(&numbers))
        ),
        false => String::new(),
    };
    let row = format!(
        "<tr><td><a href=\"{}\"><bdi>{}</bdi></a>{numbers}</td><td>{}</td><td>{}</td></tr>\n",
        link(names.first().map_or("", String::as_str)),
        escape(&title),
        c.messages.len(),
        days(&c.messages, pages)
    );
    Ok((c.messages.last().map_or(0, |m| m.date), row))
}

pub fn export(
    series: &SeriesReader,
    out: &mut ExportDir,
    pages: &Pages,
    count: &mut Count,
    stop: &StopFlag,
) -> Result<Exported> {
    // Begun first, so that no conversation gets its name.
    let mut index = out.begin(&format!("{FOLDER}index.html"))?;
    // Who is in a conversation that the phone listed under nobody, such as an RCS group under
    // its own name, takes a reading of the whole backup first.
    let mut reading = Reading::default();
    each_sound_file(series, |name, file| {
        stop.look()?;
        reading.file(name, file)
    })?;
    let mut book = Conversations {
        people: reading.end(stop)?,
        ..Conversations::default()
    };
    // The picture message whose files come next: its folder, and where it is in the book.
    let mut open: Option<(String, (usize, usize))> = None;
    let (mut n, mut strays) = (0, 0u64);
    let damaged = each_sound_file(series, |name, file| {
        if is_ours(name, "sms", "jsonl") {
            for line in read_text(file)?.lines() {
                stop.look()?;
                book.sms(&serde_json::from_str(line)?);
                n += 1;
                count(n);
            }
            return Ok(());
        }
        let mms = name.strip_prefix("mms/").and_then(|n| n.split_once('/'));
        let Some((folder, name)) = mms else {
            return Ok(()); // sims.json
        };
        stop.look()?;
        if name == "message.json" {
            let at = book.mms(&serde_json::from_slice(&read_all(file)?)?);
            open = Some((folder.into(), at));
            n += 1;
            count(n);
            return Ok(());
        }
        let message = match &open {
            Some((f, (c, m))) if f == folder => Some(&mut book.all[*c].messages[*m]),
            _ => None,
        };
        let date = message.as_ref().and_then(|m| u64::try_from(m.date).ok());
        let wanted = format!("{FOLDER}files/{folder}-{}", safe_ending(name));
        let path = beside_the_pages(&out.put(&wanted, date, file)?);
        match message.and_then(|m| m.files.iter_mut().find(|f| f.name == name)) {
            Some(f) => f.path = Some(path),
            None => strays += 1,
        }
        Ok(())
    })?;
    // Two people with one name, or one with two numbers, would look the same in the index. So
    // would two names that differ only in a hidden character.
    let titles: Vec<String> = book
        .all
        .iter()
        .map(|c| keys::words(&seen(&c.title(pages))))
        .collect();
    let mut times: HashMap<&str, usize> = HashMap::new();
    for title in &titles {
        *times.entry(title).or_default() += 1;
    }
    let mut rows = Vec::new();
    for (c, title) in book.all.iter_mut().zip(&titles) {
        c.messages.sort_by_key(|m| m.date);
        rows.push(write_pages(c, out, pages, times[title.as_str()] > 1, stop)?);
    }
    rows.sort_by_key(|(last, _)| Reverse(*last));
    let rows: String = rows.into_iter().map(|(_, row)| row).collect();
    let body = format!(
        "<h1>Messages</h1>\n<p class=\"note\">Times: {}.</p>\n<table>\n<tr><th>With</th><th>Messages</th><th>Days</th></tr>\n{rows}</table>\n",
        escape(pages.zone.name())
    );
    index.write_all(page("Messages", &body).as_bytes())?;
    out.finish(index, None)?;
    let mut warnings = Vec::new();
    if strays > 0 {
        warnings.push(format!(
            "{strays} attachment(s) in Messages/files are on no page: their messages are damaged in the backup"
        ));
    }
    Ok(Exported {
        count: n,
        damaged,
        warnings,
        ..Exported::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::phone_data::export::Names;
    use crate::category::phone_data::vcard::{Contact, ITEM};
    use crate::local_time::Zone;
    use crate::test_support::fixture;
    use serde_json::{Value, json};

    const ADA: &str = "+491705551234";

    fn row(v: Value) -> Row {
        v.as_object().unwrap().clone()
    }

    fn sms(book: &mut Conversations, from: &str, date: i64, kind: i64, body: &str) {
        book.sms(&row(
            json!({"address": from, "date": date * 1000, "type": kind, "body": body}),
        ));
    }

    fn names() -> Names {
        let mut names = Names::default();
        names.add(&Contact {
            rows: vec![
                row(json!({"mimetype": format!("{ITEM}name"), "data1": "Ada"})),
                row(json!({"mimetype": format!("{ITEM}phone_v2"), "data1": ADA})),
            ],
            ..Contact::default()
        });
        names
    }

    /// Only an iPhone knows the names of groups.
    #[test]
    fn a_group_with_a_name_has_it_as_its_title() {
        let (zone, names) = (Zone::from_rule("UTC0"), names());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let mut book = Conversations::default();
        // Who takes the name away again leaves a blank one.
        for (date, name) in [
            (2, Some("Hiking <3")),
            (1, Some("Old")),
            (3, None),
            (4, Some(" \n")),
        ] {
            let mut m: Mms = serde_json::from_value(json!({
                "mms": {"date": date, "msg_box": 2}, "thread": [ADA, "bo@example.com"],
            }))
            .unwrap();
            m.group_name = name.map(str::to_string);
            book.mms(&m);
        }
        assert_eq!(book.all.len(), 1);
        let c = &book.all[0];
        assert_eq!(c.title(&pages), "Hiking <3");
        let page = conversation_page(c, &c.messages, "", &pages);
        assert!(page.contains("<h1><bdi>Hiking &lt;3</bdi></h1>"), "{page}");
        assert!(page.contains("bo@example.com"), "{page}");
    }

    /// Other apps write the kind of a part in their own way, and some put words beside a picture.
    #[test]
    fn all_words_of_a_message_are_on_its_page() {
        let words = |parts: Value| {
            let m = json!({"mms": {"date": 1, "msg_box": 1}, "thread": [ADA], "parts": parts});
            let mut book = Conversations::default();
            book.mms(&serde_json::from_value(m).unwrap());
            let m = book.all.pop().unwrap().messages.pop().unwrap();
            (m.text, m.files.len())
        };
        let part = |ct: &str, text: &str| json!({"ct": ct, "text": text});
        for ct in [
            "text/plain",
            "TEXT/PLAIN",
            "text/plain; charset=utf-8",
            "Text/Plain;x",
        ] {
            assert_eq!(words(json!([part(ct, "Hi")])), ("Hi".into(), 0), "{ct}");
        }
        let mut picture = part("image/png", "At the sea");
        picture["file"] = "p.png".into();
        for kind in [
            "Application/SMIL",
            "application/smil+xml",
            "Application/SMIL+XML; charset=utf-8",
        ] {
            let layout = part(kind, "<smil/>");
            let all = json!([layout, picture, part("text/plain", "Look")]);
            assert_eq!(words(all), ("At the sea\nLook".into(), 1), "{kind}");
        }
        // The same text as plain text and as HTML comes once, and not in place of the other.
        let html = part("text/html", "<p>Look</p>");
        assert_eq!(
            words(json!([part("TEXT/PLAIN", "Look"), html])),
            ("Look".into(), 0)
        );
        assert_eq!(
            words(json!([picture, html])),
            ("At the sea\nLook".into(), 1)
        );
    }

    /// All but one have left the group: its messages stand beside those of that one person.
    #[test]
    fn a_talk_with_one_person_has_the_name_of_the_person() {
        let (zone, names) = (Zone::from_rule("UTC0"), names());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let mut book = Conversations::default();
        sms(&mut book, ADA, 1, 1, "only to you");
        let mut m: Mms =
            serde_json::from_value(json!({"mms": {"date": 2, "msg_box": 2}, "thread": [ADA]}))
                .unwrap();
        m.group_name = Some("Trip to Rome".into());
        book.mms(&m);
        assert_eq!((book.all.len(), book.all[0].messages.len()), (1, 2));
        assert_eq!(book.all[0].title(&pages), "Ada");
    }

    /// Google Messages writes an RCS group's own name where its people belong. A company's
    /// address is its name.
    #[test]
    fn an_rcs_group_is_named_after_its_people() {
        let (zone, names) = (Zone::from_rule("UTC0"), names());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let title = |thread: &str| {
            let mut book = Conversations::default();
            let mms = json!({
                "mms": {"date": 1, "msg_box": 1}, "thread": [thread],
                "addrs": [
                    {"address": ADA, "type": 137}, {"address": "bo@example.com", "type": 151},
                    {"address": "insert-address-token", "type": 151},
                ],
            });
            book.mms(&serde_json::from_value(mms).unwrap());
            book.all[0].title(&pages)
        };
        let group = title("abc123@rcs.google.com");
        assert!(
            ["Ada, bo@example.com", "bo@example.com, Ada"].contains(&group.as_str()),
            "{group}"
        );
        let shop = "x@bot.rcs.google.com";
        assert_eq!(title(shop), shop);
    }

    /// Who wrote each message, as the page of the conversation shows it.
    fn senders(c: &Conversation, pages: &Pages) -> Vec<String> {
        let page = conversation_page(c, &c.messages, "", pages);
        let messages = page.split("<p class=\"when\">").skip(1);
        let who = messages.map(|m| m.split(['>', '<']).nth(2).unwrap().to_string());
        who.collect()
    }

    /// All but Ada have left the group. What Bo wrote before stays Bo's.
    #[test]
    fn who_left_a_group_keeps_their_words() {
        let (zone, names) = (Zone::from_rule("UTC0"), names());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let mut book = Conversations::default();
        for (date, from) in [(1, "+491609876543"), (2, "0170 5551234"), (3, "")] {
            let mms = json!({
                "mms": {"date": date, "msg_box": 1}, "thread": [ADA],
                "addrs": [{"address": from, "type": 137}],
            });
            book.mms(&serde_json::from_value(mms).unwrap());
        }
        assert_eq!(book.all.len(), 1);
        let c = &book.all[0];
        assert_eq!(senders(c, &pages), ["+491609876543", "Ada", "Ada"]);
    }

    /// The one who stayed writes with the number spelled another way, and is in no contact: the
    /// page shows one person, not two.
    #[test]
    fn the_one_who_stayed_in_a_group_has_one_number() {
        let (zone, names) = (Zone::from_rule("UTC0"), Names::default());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let mut book = Conversations::default();
        for (date, from) in [(1, ADA), (2, "0170 5551234"), (3, "0160 5551234")] {
            let mms = json!({
                "mms": {"date": date, "msg_box": 1}, "thread": [ADA],
                "addrs": [{"address": from, "type": 137}],
            });
            book.mms(&serde_json::from_value(mms).unwrap());
        }
        assert_eq!(book.all.len(), 1);
        let who = senders(&book.all[0], &pages);
        assert_eq!(who, [ADA, ADA, "0160 5551234"], "same end, another number");
    }

    #[test]
    fn a_conversation_page_as_a_whole() {
        let (zone, names) = (Zone::from_rule("WIB-7"), names());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let mut book = Conversations::default();
        sms(
            &mut book,
            ADA,
            1_773_453_900,
            1,
            "hello <b>you</b> & \"me\"\nsecond line",
        );
        sms(&mut book, "0170 5551234", 1_773_453_960, 2, "hi");
        let files = [Some("000001-1.jpg"), Some("000001-2.mp4"), None].map(|f| Attachment {
            name: String::new(),
            path: f.map(|f| format!("files/{f}")),
        });
        let last = Message {
            date: 1_773_513_000,
            sent: true,
            from: String::new(),
            text: String::new(),
            formatting_only: false,
            files: files.into(),
        };
        book.add(vec![ADA.into()], last);
        assert_eq!(book.all.len(), 1, "two spellings of one number");
        let c = &book.all[0];
        let page = conversation_page(c, &c.messages, "", &pages);
        let wanted = fixture("../export/conversation.html").replace("\r\n", "\n");
        assert_eq!(page, wanted);
    }

    /// Their last seven digits are the same.
    #[test]
    fn two_people_do_not_share_a_conversation() {
        let mut book = Conversations::default();
        sms(&mut book, "+491705551234", 1, 1, "from one");
        sms(&mut book, "+491605551234", 2, 1, "from another");
        assert_eq!(book.all.len(), 2);
    }

    /// A sender with only seven digits fits two people. It joins one of them, in whatever order
    /// the messages come, and the two stay apart.
    #[test]
    fn a_short_number_does_not_join_two_people() {
        let numbers = ["5557777", "+491705557777", "+491605557777"];
        for order in [[0, 1, 2], [1, 0, 2], [1, 2, 0], [2, 0, 1]] {
            let mut book = Conversations::default();
            for (date, n) in order.iter().enumerate() {
                sms(&mut book, numbers[*n], date as i64, 1, "x");
            }
            let mut members: Vec<&str> = book.all.iter().map(|c| c.members[0].as_str()).collect();
            members.sort();
            assert_eq!(members, ["+491605557777", "+491705557777"], "{order:?}");
            let sizes: Vec<usize> = book.all.iter().map(|c| c.messages.len()).collect();
            assert_eq!(sizes.iter().sum::<usize>(), 3, "{order:?}");
        }
    }

    /// The shorter is the end of the longer, but both say which country they are of.
    #[test]
    fn two_countries_are_two_conversations() {
        let mut book = Conversations::default();
        sms(&mut book, "+49 1555 1234567", 1, 1, "from Germany");
        sms(&mut book, "+1 555 1234567", 2, 1, "from America");
        assert_eq!(book.all.len(), 2);
    }

    /// The first number of the group fits both, the second one of them better.
    #[test]
    fn a_message_joins_the_conversation_that_fits_best() {
        let mut book = Conversations::default();
        let mut add = |members: [&str; 2]| {
            let message = Message {
                date: 1,
                sent: false,
                from: String::new(),
                text: String::new(),
                formatting_only: false,
                files: Vec::new(),
            };
            book.add(members.map(String::from).into(), message).0
        };
        assert_eq!(add(["+491705557777", "5551234"]), 0);
        assert_eq!(add(["+491605557777", "01715551234"]), 1);
        assert_eq!(add(["5557777", "+491715551234"]), 1);
    }

    #[test]
    fn other_spellings_of_a_number_are_one_conversation() {
        let mut book = Conversations::default();
        sms(&mut book, "+49 (0)170 5551234", 1, 1, "one");
        sms(&mut book, "+491705551234", 2, 1, "two");
        sms(&mut book, "+52 1 55 1234 5678", 3, 1, "uno");
        sms(&mut book, "+52 55 1234 5678", 4, 1, "dos");
        assert_eq!(book.all.len(), 2);
    }

    #[test]
    fn a_group_is_a_conversation_of_its_own_and_says_who_wrote() {
        let mut book = Conversations::default();
        let mms = json!({
            "mms": {"date": 5, "msg_box": 1, "sub": "GrÃ¶Ã\u{9f}e"},
            "thread": ["+1555", ADA],
            "addrs": [{"address": ADA, "type": 137}, {"address": "insert-address-token", "type": 151}],
            "parts": [
                {"ct": "application/smil", "text": "<smil/>"},
                {"ct": "text/plain", "text": "look"},
                {"ct": "image/jpeg", "file": "2.jpg"},
            ],
        });
        book.mms(&serde_json::from_value(mms).unwrap());
        sms(&mut book, ADA, 6, 1, "only to you");
        assert_eq!(book.all.len(), 2);
        let m = &book.all[0].messages[0];
        assert_eq!((m.from.as_str(), m.sent, m.date), (ADA, false, 5));
        assert_eq!(m.text, "Größe\nlook");
        assert_eq!(m.files.len(), 1);
    }

    /// Some gateways send the text of a mail as HTML. A page shows its text, never its markup.
    #[test]
    fn the_text_of_a_picture_message_in_html_is_shown_as_text() {
        let (zone, names) = (Zone::from_rule("UTC0"), names());
        let pages = Pages {
            zone: &zone,
            names: &names,
        };
        let mut book = Conversations::default();
        let html = "<html><head><title>Mail</title><style>p{color:red}</style><script>alert(1)</script></head>\
            <body><p onclick=\"alert(2)\">Hello <b>Ada</b> &amp; &lt;Bob&gt;</p><img src=x onerror=alert(3)>\
            <br>Bye&nbsp;now</body></html>";
        for parts in [
            json!([{"ct": "text/html; charset=utf-8", "text": html}]),
            json!([{"ct": "text/html", "text": "<div><br><style>b{}</style></div>"}]),
            json!([{"ct": "text/plain", "text": "plain"}, {"ct": "text/html", "text": "<p>plain</p>"}]),
            // Some gateways put a blank text beside it.
            json!([{"ct": "text/plain", "text": " \r\n"}, {"ct": "text/html", "text": "<p>only here</p>"}]),
        ] {
            let mms = json!({
                "mms": {"date": 5, "msg_box": 1}, "thread": [ADA],
                "addrs": [{"address": ADA, "type": 137}], "parts": parts,
            });
            book.mms(&serde_json::from_value(mms).unwrap());
        }
        let c = &book.all[0];
        let texts: Vec<&str> = c.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            ["Hello Ada & <Bob>\nBye now", "", "plain", "only here"]
        );
        let page = conversation_page(c, &c.messages, "", &pages);
        let shown = "<p dir=\"auto\">Hello Ada &amp; &lt;Bob&gt;\nBye now</p>";
        assert!(page.contains(shown), "{page}");
        for markup in [
            "alert",
            "color:red",
            "onclick",
            "onerror",
            "<b>",
            "<img",
            "Mail",
        ] {
            assert!(!page.contains(markup), "{markup}: {page}");
        }
        let note = "<p class=\"note\">This message held only formatting, and no text.</p>";
        assert_eq!(page.matches(note).count(), 1, "{page}");
    }

    #[test]
    fn the_ending_of_an_attachment_is_never_the_senders() {
        assert_eq!(safe_ending("1.jpg"), "1.jpg");
        assert_eq!(safe_ending("1.txt"), "1.txt");
        assert_eq!(safe_ending("1.html"), "1.html.bin");
        assert_eq!(safe_ending("run"), "run.bin");
    }
}
