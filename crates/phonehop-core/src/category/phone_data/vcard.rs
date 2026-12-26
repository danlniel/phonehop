//! Contacts as vCard 3.0, the newest version that Android's own importer reads. phonehop reads
//! only cards that it wrote. What vCard has no word for is in `X-PHONEHOP-…`.

use serde_json::Value;

use crate::category::phone_data::{Row, base64, text};
use crate::{Error, Result};

/// What Android's own kinds of rows begin with.
pub const ITEM: &str = "vnd.android.cursor.item/";
const LINE: usize = 75;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Contact {
    /// The type of its account, never the name; None: the phone's own.
    pub account: Option<String>,
    pub starred: bool,
    pub groups: Vec<String>,
    pub rows: Vec<Row>,
    /// Empty: none.
    pub photo: Vec<u8>,
}

/// A kind of row with a value in `data1` (an address has more), a type in `data2`, and for
/// type 0 the user's own word in `data3`.
struct Typed {
    mime: &'static str,
    property: &'static str,
    /// Android's types that vCard has words for.
    words: &'static [(i64, &'static str)],
    /// Those that only Apple has labels for; they are for other programs to read.
    labels: &'static [(i64, &'static str)],
}

const TYPED: [Typed; 6] = [
    Typed {
        mime: "phone_v2",
        property: "TEL",
        words: &[
            (1, "HOME"),
            (2, "CELL"),
            (3, "WORK"),
            (4, "WORK,FAX"),
            (5, "HOME,FAX"),
            (6, "PAGER"),
            (7, "VOICE"),
        ],
        labels: &[],
    },
    Typed {
        mime: "email_v2",
        property: "EMAIL",
        words: &[
            (1, "INTERNET,HOME"),
            (2, "INTERNET,WORK"),
            (3, "INTERNET"),
            (4, "INTERNET,CELL"),
        ],
        labels: &[],
    },
    Typed {
        mime: ADDRESS,
        property: "ADR",
        words: &[(1, "HOME"), (2, "WORK")],
        labels: &[],
    },
    Typed {
        mime: "website",
        property: "URL",
        words: &[],
        labels: &[],
    },
    Typed {
        mime: "contact_event",
        property: "X-ABDATE",
        words: &[],
        labels: &[(1, "Anniversary"), (2, "Other")],
    },
    Typed {
        mime: "relation",
        property: "X-ABRELATEDNAMES",
        words: &[],
        labels: &[
            (1, "Assistant"),
            (2, "Brother"),
            (3, "Child"),
            (5, "Father"),
            (6, "Friend"),
            (7, "Manager"),
            (8, "Mother"),
            (9, "Parent"),
            (10, "Partner"),
            (13, "Sister"),
            (14, "Spouse"),
        ],
    },
];

const ADDRESS: &str = "postal-address_v2";
/// `ADR` is: post office box; more; street; city; region; postcode; country.
const ADDRESS_COLUMNS: [&str; 7] = [
    "data5", "data6", "data4", "data7", "data8", "data9", "data10",
];
const STREET: usize = 2;
/// `N` is: family; given; middle; prefix; suffix.
const NAME_COLUMNS: [&str; 5] = ["data3", "data2", "data5", "data4", "data6"];
const PHONETIC: [(&str, &str); 3] = [
    ("X-PHONETIC-FIRST-NAME", "data7"),
    ("X-PHONETIC-MIDDLE-NAME", "data8"),
    ("X-PHONETIC-LAST-NAME", "data9"),
];
const BIRTHDAY: i64 = 3;
/// Apple's way to write a birthday without a year.
const NO_YEAR: &str = "1604";

fn mime(row: &Row) -> String {
    let m = text(row, "mimetype");
    m.strip_prefix(ITEM).unwrap_or(&m).to_string()
}

/// Android keeps the columns of a contact as text, numbers too.
fn number(row: &Row, column: &str) -> i64 {
    text(row, column).parse().unwrap_or(0)
}

const FIRST_CHOICE: &str = "is_super_primary";

/// Without what is empty, and without the 0 that most rows have in `is_super_primary`.
fn only_what_counts(row: &Row, columns: &[&str]) -> Row {
    let has = |(k, v): &(&String, &Value)| {
        let empty = v.is_null() || **v == "" || (*k == FIRST_CHOICE && **v == 0);
        columns.contains(&k.as_str()) && !empty
    };
    row.iter()
        .filter(has)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

struct Card {
    out: String,
    items: u32,
    jobs: u32,
}

impl Card {
    /// The next `item1.`, which ties properties together.
    fn item(&mut self) -> String {
        self.items += 1;
        format!("item{}.", self.items)
    }

    /// One property, folded into lines of 75 bytes.
    fn line(&mut self, start: &str, value: &str) {
        let line = format!("{start}:{value}");
        let mut room = LINE;
        for c in line.chars() {
            if c.len_utf8() > room {
                self.out.push_str("\r\n ");
                room = LINE - 1;
            }
            self.out.push(c);
            room -= c.len_utf8();
        }
        self.out.push_str("\r\n");
    }

    fn text(&mut self, start: &str, value: &str) {
        if !value.is_empty() {
            self.line(start, &escape(value));
        }
    }

    fn list(&mut self, start: &str, values: &[String], separator: &str) {
        let values: Vec<String> = values.iter().map(|v| escape(v)).collect();
        self.line(start, &values.join(separator));
    }

    fn typed(&mut self, t: &Typed, row: &Row) {
        let of_type = number(row, "data2");
        let word =
            |of: &[(i64, &'static str)]| of.iter().find(|(n, _)| *n == of_type).map(|(_, w)| *w);
        let label = match word(t.labels) {
            Some(l) => format!("_$!<{l}>!$_"),
            None if of_type == 0 => text(row, "data3"),
            None => String::new(),
        };
        let item = if label.is_empty() {
            String::new()
        } else {
            self.item()
        };
        let mut start = format!("{item}{}", t.property);
        let mut words: Vec<&str> = word(t.words).into_iter().collect();
        let known = !words.is_empty() || of_type == 0;
        if number(row, FIRST_CHOICE) == 1 {
            words.push("PREF");
        }
        if !words.is_empty() {
            start.push_str(&format!(";TYPE={}", words.join(",")));
        }
        if !known {
            start.push_str(&format!(";X-PHONEHOP-TYPE={of_type}"));
        }
        if t.mime == ADDRESS {
            let mut parts = ADDRESS_COLUMNS.map(|c| text(row, c));
            if parts.iter().all(String::is_empty) {
                parts[STREET] = text(row, "data1");
            }
            self.list(&start, &parts, ";");
        } else {
            self.line(&start, &escape(&text(row, "data1")));
        }
        if !label.is_empty() {
            self.text(&format!("{item}X-ABLabel"), &label);
        }
    }

    fn row(&mut self, row: &Row) {
        let kind = mime(row);
        match kind.as_str() {
            "name" => {
                let mut parts = NAME_COLUMNS.map(|c| text(row, c));
                if parts.iter().all(String::is_empty) {
                    parts[1] = text(row, "data1");
                }
                self.list("N", &parts, ";");
                for (property, column) in PHONETIC {
                    self.text(property, &text(row, column));
                }
            }
            "organization" => {
                // Another job keeps its own title.
                let item = if self.jobs == 0 {
                    String::new()
                } else {
                    self.item()
                };
                self.jobs += 1;
                let (company, part) = (text(row, "data1"), text(row, "data5"));
                self.list(&format!("{item}ORG"), &[company, part], ";");
                self.text(&format!("{item}TITLE"), &text(row, "data4"));
            }
            "nickname" => self.text("NICKNAME", &text(row, "data1")),
            "note" => self.text("NOTE", &text(row, "data1")),
            "contact_event" if number(row, "data2") == BIRTHDAY => {
                let date = text(row, "data1");
                match date.strip_prefix("--") {
                    Some(day) => self.line(
                        &format!("BDAY;X-APPLE-OMIT-YEAR={NO_YEAR}"),
                        &format!("{NO_YEAR}-{}", escape(day)),
                    ),
                    None => self.text("BDAY", &date),
                }
            }
            _ => match TYPED.iter().find(|t| t.mime == kind) {
                Some(t) => self.typed(t, row),
                // Android's own, without a word in vCard. An app's rows go: they are of no use
                // without its account.
                None if !kind.contains("vnd.") => {
                    if kind == "sip_address" {
                        self.text("IMPP", &format!("sip:{}", text(row, "data1")));
                    }
                    self.text("X-PHONEHOP-ROW", &Value::Object(row.clone()).to_string());
                }
                None => {}
            },
        }
    }
}

pub fn write(c: &Contact) -> String {
    let find = |kind: &str| c.rows.iter().find(|r| mime(r) == kind);
    let name = find("name").map(|r| text(r, "data1"));
    let shown = name.clone().filter(|n| !n.is_empty()).or_else(|| {
        let other = ["organization", "phone_v2", "email_v2"]
            .into_iter()
            .find_map(find);
        other.map(|r| text(r, "data1"))
    });
    let mut card = Card {
        out: "BEGIN:VCARD\r\nVERSION:3.0\r\n".into(),
        items: 0,
        jobs: 0,
    };
    // vCard needs both. An empty `N` says that the contact has no name.
    card.line("FN", &escape(&shown.unwrap_or_default()));
    if name.is_none() {
        card.line("N", ";;;;");
    }
    c.rows.iter().for_each(|r| card.row(r));
    if !c.groups.is_empty() {
        card.list("CATEGORIES", &c.groups, ",");
    }
    if !c.photo.is_empty() {
        let kind = if c.photo.starts_with(b"\x89PNG") {
            "PNG"
        } else {
            "JPEG"
        };
        card.line(
            &format!("PHOTO;ENCODING=b;TYPE={kind}"),
            &base64::encode(&c.photo),
        );
    }
    if c.starred {
        card.line("X-PHONEHOP-STARRED", "1");
    }
    card.text(
        "X-PHONEHOP-ACCOUNT",
        c.account.as_deref().unwrap_or_default(),
    );
    card.line("END", "VCARD");
    card.out
}

pub fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\\' | ',' | ';' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// The values between `separator`s that are not escaped, without their escapes.
pub fn split(value: &str, separator: char) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        let last = out.last_mut().expect("never empty");
        match c {
            '\\' => match chars.next() {
                Some('n' | 'N') => last.push('\n'),
                Some(c) => last.push(c),
                None => {}
            },
            c if c == separator => out.push(String::new()),
            c => last.push(c),
        }
    }
    out
}

/// A line of a vCard or an iCalendar file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    /// `item1` in `item1.TEL`.
    pub group: String,
    pub name: String,
    pub params: Vec<(String, String)>,
    /// Still escaped.
    pub value: String,
}

impl Property {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn text(&self) -> String {
        split(&self.value, '\0').concat()
    }
}

/// The lines of a file, unfolded and taken apart.
pub fn properties(file: &str) -> Vec<Property> {
    let whole = file.replace("\r\n ", "");
    whole
        .split("\r\n")
        .filter_map(|line| {
            // phonehop quotes a parameter only in iCalendar (a guest's name).
            let mut quoted = false;
            let colon = line.find(|c| {
                quoted ^= c == '"';
                c == ':' && !quoted
            })?;
            let mut start = line[..colon].split(';');
            let full = start.next()?;
            let (group, name) = full.split_once('.').unwrap_or(("", full));
            let params = start.filter_map(|p| p.split_once('='));
            Some(Property {
                group: group.into(),
                name: name.into(),
                params: params
                    .map(|(n, v)| (n.into(), v.trim_matches('"').into()))
                    .collect(),
                value: line[colon + 1..].into(),
            })
        })
        .collect()
}

pub fn read(file: &str) -> Result<Vec<Contact>> {
    let damaged = || Error::Format("the contacts in the backup are damaged".into());
    let mut contacts = Vec::new();
    let mut card: Option<Vec<Property>> = None;
    for p in properties(file) {
        match (p.name.as_str(), p.value.as_str()) {
            ("BEGIN", "VCARD") if card.is_none() => card = Some(Vec::new()),
            ("BEGIN", "VCARD") => return Err(damaged()),
            ("END", "VCARD") => contacts.push(contact(&card.take().ok_or_else(damaged)?)?),
            _ => card.as_mut().ok_or_else(damaged)?.push(p),
        }
    }
    match card {
        Some(_) => Err(damaged()),
        None => Ok(contacts),
    }
}

fn new_row(kind: &str) -> Row {
    let mut row = Row::new();
    row.insert("mimetype".into(), format!("{ITEM}{kind}").into());
    row
}

fn put(row: &mut Row, column: &str, value: String) {
    if !value.is_empty() {
        row.insert(column.into(), value.into());
    }
}

fn with_text(kind: &str, value: String) -> Row {
    let mut row = new_row(kind);
    put(&mut row, "data1", value);
    row
}

fn contact(card: &[Property]) -> Result<Contact> {
    let value = |name: &str| {
        card.iter()
            .find(|p| p.name == name)
            .map(Property::text)
            .unwrap_or_default()
    };
    let mut c = Contact::default();
    for p in card {
        match p.name.as_str() {
            "N" => {
                let parts = split(&p.value, ';');
                if parts.iter().all(String::is_empty) {
                    continue;
                }
                let mut row = with_text("name", value("FN"));
                for (column, part) in NAME_COLUMNS.into_iter().zip(parts) {
                    put(&mut row, column, part);
                }
                for (property, column) in PHONETIC {
                    put(&mut row, column, value(property));
                }
                c.rows.push(row);
            }
            "ORG" => {
                let mut parts = split(&p.value, ';').into_iter();
                let mut row = with_text("organization", parts.next().unwrap_or_default());
                put(&mut row, "data5", parts.next().unwrap_or_default());
                let title = card
                    .iter()
                    .find(|q| q.name == "TITLE" && q.group == p.group);
                put(
                    &mut row,
                    "data4",
                    title.map(Property::text).unwrap_or_default(),
                );
                c.rows.push(row);
            }
            "NICKNAME" => c.rows.push(with_text("nickname", p.text())),
            "NOTE" => c.rows.push(with_text("note", p.text())),
            "BDAY" => {
                let date = p.text();
                let date = match p.param("X-APPLE-OMIT-YEAR") {
                    Some(year) => date.replacen(&format!("{year}-"), "--", 1),
                    None => date,
                };
                let mut row = with_text("contact_event", date);
                row.insert("data2".into(), BIRTHDAY.into());
                c.rows.push(row);
            }
            "CATEGORIES" => c.groups = split(&p.value, ','),
            "PHOTO" => {
                c.photo = base64::decode(&p.value)
                    .ok_or_else(|| Error::Format("a photo of a contact is damaged".into()))?;
            }
            "X-PHONEHOP-STARRED" => c.starred = true,
            "X-PHONEHOP-ACCOUNT" => c.account = Some(p.text()),
            "X-PHONEHOP-ROW" => {
                if let Value::Object(row) = serde_json::from_str(&p.text())? {
                    c.rows.push(row);
                }
            }
            name => {
                if let Some(t) = TYPED.iter().find(|t| t.property == name) {
                    c.rows.push(typed_row(t, p, card));
                }
            }
        }
    }
    Ok(c)
}

fn typed_row(t: &Typed, p: &Property, card: &[Property]) -> Row {
    let mut row = new_row(t.mime);
    if t.mime == ADDRESS {
        for (column, part) in ADDRESS_COLUMNS.into_iter().zip(split(&p.value, ';')) {
            put(&mut row, column, part);
        }
    } else {
        put(&mut row, "data1", p.text());
    }
    let words = p.param("TYPE").unwrap_or_default();
    let bare = words
        .strip_suffix("PREF")
        .unwrap_or(words)
        .trim_end_matches(',');
    if bare.len() < words.len() {
        row.insert(FIRST_CHOICE.into(), 1.into());
    }
    let of_type = match p.param("X-PHONEHOP-TYPE") {
        Some(n) => n.parse().unwrap_or(0),
        None => t
            .words
            .iter()
            .find(|(_, w)| *w == bare)
            .map_or(0, |(n, _)| *n),
    };
    row.insert("data2".into(), of_type.into());
    let label = |l: &&Property| l.name == "X-ABLabel" && l.group == p.group;
    if let Some(l) = card
        .iter()
        .find(label)
        .filter(|_| of_type == 0 && !p.group.is_empty())
    {
        put(&mut row, "data3", l.text());
    }
    row
}

impl Contact {
    /// From a line of the helper. The columns that no contact shows are left out.
    pub fn from_phone(line: &Value, photo: Vec<u8>, account: Option<String>) -> Contact {
        const COLUMNS: [&str; 12] = [
            "mimetype",
            "data1",
            "data2",
            "data3",
            "data4",
            "data5",
            "data6",
            "data7",
            "data8",
            "data9",
            "data10",
            FIRST_CHOICE,
        ];
        let list = |name: &str| line[name].as_array().cloned().unwrap_or_default();
        let rows = list("data").into_iter().filter_map(|r| match r {
            Value::Object(r) => Some(only_what_counts(&r, &COLUMNS)),
            _ => None,
        });
        let titles = list("groups");
        Contact {
            account,
            starred: line["starred"] == 1,
            groups: titles
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            rows: rows.collect(),
            photo,
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub fn row(mime: &str, columns: Value) -> Row {
        let mut r = columns.as_object().unwrap().clone();
        r.insert("mimetype".into(), format!("{ITEM}{mime}").into());
        r
    }

    fn ada() -> Contact {
        Contact {
            account: None,
            starred: true,
            groups: vec!["Family".into(), "Boat, club".into()],
            photo: b"\xff\xd8\xff photo".to_vec(),
            rows: vec![
                row(
                    "name",
                    json!({"data1": "Dr. Ada Größe", "data2": "Ada", "data3": "Größe", "data4": "Dr."}),
                ),
                row(
                    "phone_v2",
                    json!({"data1": "+49 170 5551234", "data2": 2, "is_super_primary": 1}),
                ),
                row(
                    "phone_v2",
                    json!({"data1": "110", "data2": 0, "data3": "Boat; club"}),
                ),
                row("phone_v2", json!({"data1": "5", "data2": 8})),
                row("email_v2", json!({"data1": "ada@example.com", "data2": 1})),
                row(
                    "postal-address_v2",
                    json!({"data2": 1, "data4": "Main St 1\nFloor 2", "data7": "Köln", "data9": "50667", "data10": "DE"}),
                ),
                row(
                    "organization",
                    json!({"data1": "Boats, Inc; Ltd", "data4": "Captain", "data5": "Sails"}),
                ),
                row(
                    "organization",
                    json!({"data1": "Harbour", "data4": "Guard"}),
                ),
                row("nickname", json!({"data1": "Addie"})),
                row(
                    "note",
                    json!({"data1": "two lines,\nand a semicolon; a back\\slash 👋"}),
                ),
                row(
                    "website",
                    json!({"data1": "https://example.com/a?b=1,2;3", "data2": 7}),
                ),
                row("contact_event", json!({"data1": "--04-15", "data2": 3})),
                row("contact_event", json!({"data1": "2001-02-03", "data2": 1})),
                row("relation", json!({"data1": "Bob", "data2": 14})),
                row(
                    "sip_address",
                    json!({"data1": "ada@sip.example.com", "data2": 3}),
                ),
            ],
        }
    }

    /// Everything that phonehop writes comes back. The rows' order may change.
    #[test]
    fn a_contact_survives_its_card() {
        let sorted = |mut c: Contact| {
            c.rows.sort_by_key(|r| Value::Object(r.clone()).to_string());
            c
        };
        let mut from_google = ada();
        from_google.account = Some("com.google".into());
        let nameless = Contact {
            rows: vec![row("phone_v2", json!({"data1": "110", "data2": 2}))],
            ..Contact::default()
        };
        let cards: String = [&ada(), &from_google, &nameless].map(write).concat();
        let back: Vec<Contact> = read(&cards).unwrap().into_iter().map(sorted).collect();
        assert_eq!(back, [sorted(ada()), sorted(from_google), sorted(nameless)]);
    }

    /// What other programs read: the words of vCard 3.0, and lines of at most 75 bytes.
    #[test]
    fn the_card_is_vcard_3() {
        let card = write(&ada());
        let lines: Vec<&str> = card.split("\r\n").collect();
        assert!(lines.iter().all(|l| l.len() <= 75), "{card}");
        assert_eq!(lines[..2], ["BEGIN:VCARD", "VERSION:3.0"]);
        let whole = card.replace("\r\n ", "");
        for line in [
            "FN:Dr. Ada Größe",
            "N:Größe;Ada;;Dr.;",
            "TEL;TYPE=CELL,PREF:+49 170 5551234",
            "item1.TEL:110",
            "item1.X-ABLabel:Boat\\; club",
            "TEL;X-PHONEHOP-TYPE=8:5",
            "EMAIL;TYPE=INTERNET,HOME:ada@example.com",
            "ADR;TYPE=HOME:;;Main St 1\\nFloor 2;Köln;;50667;DE",
            "ORG:Boats\\, Inc\\; Ltd;Sails",
            "TITLE:Captain",
            "item2.ORG:Harbour;",
            "item2.TITLE:Guard",
            "BDAY;X-APPLE-OMIT-YEAR=1604:1604-04-15",
            "CATEGORIES:Family,Boat\\, club",
            "IMPP:sip:ada@sip.example.com",
        ] {
            assert!(
                whole.contains(&format!("\r\n{line}\r\n")),
                "{line}\n{whole}"
            );
        }
        assert!(
            whole.contains("\r\nPHOTO;ENCODING=b;TYPE=JPEG:/9j/"),
            "{whole}"
        );
        assert!(!whole.contains("com.google"));
    }

    /// Android keeps the columns of a contact as text, numbers too, and fills in some itself.
    #[test]
    fn rows_as_android_gives_them() {
        let phone_v2 = |of_type: &str, first: u64| {
            json!({"mimetype": format!("{ITEM}phone_v2"), "data1": "110", "data2": of_type,
                "data4": "+49110", "is_super_primary": first})
        };
        let line = json!({"starred": 1, "groups": ["Family"], "data": [
            phone_v2("2", 1),
            phone_v2("8", 0),
            {"mimetype": format!("{ITEM}postal-address_v2"), "data1": "Main St 1", "data2": "1",
                "is_super_primary": 0},
            {"mimetype": format!("{ITEM}contact_event"), "data1": "--04-15", "data2": "3",
                "is_super_primary": 0},
            {"mimetype": format!("{ITEM}im"), "data1": "ada", "data2": "3", "data5": "-1",
                "data6": "Matrix", "is_super_primary": 0},
            {"mimetype": format!("{ITEM}vnd.com.whatsapp.profile"), "data1": "49110@s.whatsapp.net",
                "is_super_primary": 0},
        ]});
        let card = write(&Contact::from_phone(&line, Vec::new(), None));
        for line in [
            "TEL;TYPE=CELL,PREF:110",
            "TEL;X-PHONEHOP-TYPE=8:110",
            "ADR;TYPE=HOME:;;Main St 1;;;;",
            "BDAY;X-APPLE-OMIT-YEAR=1604:1604-04-15",
        ] {
            assert!(card.contains(&format!("\r\n{line}\r\n")), "{line}\n{card}");
        }
        assert!(
            !card.contains("whatsapp"),
            "of no use without the app's account: {card}"
        );
        let back = read(&card).unwrap().remove(0);
        assert!(back.starred);
        assert_eq!(back.groups, ["Family"]);
        let im = json!({"data1": "ada", "data2": "3", "data5": "-1", "data6": "Matrix"});
        assert!(back.rows.contains(&row("im", im)), "{:?}", back.rows);
    }

    #[test]
    fn a_damaged_card_is_an_error_and_not_half_a_contact() {
        for cut in [
            "BEGIN:VCARD\r\nFN:Ada\r\n",
            "BEGIN:VCARD\r\n",
            "BEGIN:VCARD\r\nFN:Ada\r\nBEGIN:VCARD\r\nFN:Bob\r\nEND:VCARD\r\n",
            "FN:Ada\r\nEND:VCARD\r\n",
        ] {
            assert!(read(cut).is_err(), "{cut}");
        }
        assert_eq!(read("").unwrap(), []);
    }
}
