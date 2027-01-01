//! The tags of an XML file, read piece by piece. A file can have many GB, and one picture in it
//! hundreds of MB: only the values that somebody wants are ever in memory, each with a limit.
//!
//! It is not a whole XML reader. The app writes tags and attributes and nothing else, and it
//! writes an emoji as two halves (`&#55357;&#56832;`), which XML forbids and other readers refuse.

use std::io::{ErrorKind, Read};

use crate::stop::StopFlag;
use crate::{Error, Result};

/// So much is read at once, and between two of them a stop counts.
const PIECE: usize = 64 * 1024;
/// The names in these files are short.
const LONGEST_NAME: usize = 64;
/// `&#x10FFFF;` without its ends.
const LONGEST_REFERENCE: usize = 8;
const REPLACEMENT: char = '\u{fffd}';

/// What to do with the value of an attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Nobody needs it.
    Pass,
    /// Text of at most so many bytes.
    Text(usize),
    /// Base64 of at most so many bytes, decoded.
    Bytes(u64),
    /// The same, only to know how many bytes there are.
    Size(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Bytes(Vec<u8>),
    Size(u64),
    TooLong,
    /// Not base64.
    Damaged,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    /// The wanted ones, each once.
    pub attributes: Vec<(&'static str, Value)>,
    /// It ends itself: `<a/>`.
    pub closed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Open(Tag),
    Close(String),
    /// A tag that breaks the rules. The next one is read again.
    Broken,
}

/// Which attributes of a tag are wanted. The name comes back as a constant of the caller.
pub type Wants<'w> = dyn Fn(&str, &str) -> Option<(&'static str, Want)> + 'w;

/// Why a tag could not be read to its end.
enum Halt {
    /// The file ends here.
    End,
    Broken,
    Failed(Error),
}

impl From<Error> for Halt {
    fn from(e: Error) -> Halt {
        Halt::Failed(e)
    }
}

type Step<T> = std::result::Result<T, Halt>;

pub struct Tags<'a> {
    from: &'a mut dyn Read,
    stop: &'a StopFlag,
    buffer: Vec<u8>,
    at: usize,
    ended: bool,
    damaged: bool,
    /// How many times a file begins here: `<?xml …?>`.
    declared: u64,
    /// There was a tag already.
    inside: bool,
}

/// The value of a letter in base64, or one of these.
const NOT_BASE64: u8 = 0xff;
const BLANK: u8 = 0xfe;
const PADDING: u8 = 0xfd;
const BASE64: [u8; 256] = {
    let mut table = [NOT_BASE64; 256];
    let letters = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut i = 0;
    while i < letters.len() {
        table[letters[i] as usize] = i as u8;
        i += 1;
    }
    table[b' ' as usize] = BLANK;
    table[b'\n' as usize] = BLANK;
    table[b'\r' as usize] = BLANK;
    table[b'\t' as usize] = BLANK;
    table[b'=' as usize] = PADDING;
    table
};

impl<'a> Tags<'a> {
    pub fn new(from: &'a mut dyn Read, stop: &'a StopFlag) -> Self {
        Tags {
            from,
            stop,
            buffer: Vec::new(),
            at: 0,
            ended: false,
            damaged: false,
            declared: 0,
            inside: false,
        }
    }

    /// The file could not be read to its end: a ZIP file with an error in it, say. Or it ends
    /// inside a tag or a remark.
    pub fn damaged(&self) -> bool {
        self.damaged
    }

    /// How many files say that they begin here. Each can also leave that out.
    pub fn declared(&self) -> u64 {
        self.declared
    }

    /// The next tag; None at the end of the file, also when that is in the middle of a tag.
    pub fn next(&mut self, wants: &Wants) -> Result<Option<Event>> {
        loop {
            return match self.event(wants) {
                Ok(Some(event)) => Ok(Some(event)),
                Ok(None) => continue,
                Err(Halt::End) => Ok(None),
                Err(Halt::Broken) => Ok(Some(Event::Broken)),
                Err(Halt::Failed(e)) => Err(e),
            };
        }
    }

    /// There is at least one byte in the buffer after this.
    fn fill(&mut self) -> Step<()> {
        if self.at < self.buffer.len() {
            return Ok(());
        }
        if self.ended {
            return Err(Halt::End);
        }
        self.stop.look()?;
        self.buffer.resize(PIECE, 0);
        self.at = 0;
        let read = loop {
            match self.from.read(&mut self.buffer) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                read => break read,
            }
        };
        let n = match read {
            Ok(n) => n,
            // Damage inside a ZIP file. What came before it is worth having.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::UnexpectedEof
                ) =>
            {
                self.damaged = true;
                0
            }
            Err(e) => {
                self.buffer.clear();
                return Err(Halt::Failed(e.into()));
            }
        };
        self.buffer.truncate(n);
        if n == 0 {
            self.ended = true;
            return Err(Halt::End);
        }
        Ok(())
    }

    fn peek(&mut self) -> Step<u8> {
        self.fill()?;
        Ok(self.buffer[self.at])
    }

    fn take(&mut self) -> Step<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Ok(byte)
    }

    /// Gives `each` everything before the first byte that `ends`, piece by piece, and that byte
    /// itself, which stays.
    fn run(&mut self, ends: impl Fn(u8) -> bool, mut each: impl FnMut(&[u8])) -> Step<u8> {
        loop {
            self.fill()?;
            let rest = &self.buffer[self.at..];
            match rest.iter().position(|b| ends(*b)) {
                Some(n) => {
                    each(&rest[..n]);
                    self.at += n;
                    return Ok(self.buffer[self.at]);
                }
                None => {
                    each(rest);
                    self.at = self.buffer.len();
                }
            }
        }
    }

    /// Passes over everything up to and with `end`: `-->` or `?>`. Its first byte again leaves
    /// the search where it was: `--->` ends a comment, too.
    fn pass(&mut self, end: &[u8]) -> Step<()> {
        let mut found = 0;
        while found < end.len() {
            let byte = self.take()?;
            found = match byte {
                b if b == end[found] => found + 1,
                b if b == end[0] => found.min(end.len() - 1).max(1),
                _ => 0,
            };
        }
        Ok(())
    }

    fn event(&mut self, wants: &Wants) -> Step<Option<Event>> {
        self.run(|b| b == b'<', |_| {})?;
        self.at += 1;
        let event = self.after_the_bracket(wants);
        self.damaged |= matches!(event, Err(Halt::End));
        event
    }

    fn after_the_bracket(&mut self, wants: &Wants) -> Step<Option<Event>> {
        match self.peek()? {
            b'?' => {
                self.at += 1;
                match self.name() {
                    Ok(name) => self.declared += u64::from(name == "xml"),
                    Err(Halt::Broken) => {}
                    Err(why) => return Err(why),
                }
                self.pass(b"?>").map(|()| None)
            }
            b'!' => {
                self.at += 1;
                let first = self.peek()?;
                if first == b'-' {
                    self.at += 1;
                    if self.peek()? == b'-' {
                        self.at += 1;
                        return self.pass(b"-->").map(|()| None);
                    }
                }
                // Between other tags, one wrong letter of a tag can look like this.
                if self.inside && first != b'D' && first != b'[' {
                    return Err(Halt::Broken);
                }
                // It could define names for texts, one inside the other, without an end.
                let why = "it declares a document type, which no such backup does";
                Err(Halt::Failed(Error::Format(why.into())))
            }
            b'/' => {
                self.at += 1;
                let name = self.name()?;
                self.blanks()?;
                match self.take()? {
                    b'>' => Ok(Some(Event::Close(name))),
                    _ => Err(Halt::Broken),
                }
            }
            _ => {
                self.inside = true;
                self.tag(wants).map(|tag| Some(Event::Open(tag)))
            }
        }
    }

    fn blanks(&mut self) -> Step<u8> {
        self.run(|b| !b.is_ascii_whitespace(), |_| {})
    }

    fn name(&mut self) -> Step<String> {
        let mut name = String::new();
        let mut long = false;
        self.run(
            |b| !(b.is_ascii_alphanumeric() || b"_-.:".contains(&b)),
            |piece| match name.len() + piece.len() <= LONGEST_NAME {
                true => name.extend(piece.iter().map(|b| char::from(*b))),
                false => long = true,
            },
        )?;
        match name.is_empty() || long {
            true => Err(Halt::Broken),
            false => Ok(name),
        }
    }

    fn tag(&mut self, wants: &Wants) -> Step<Tag> {
        let mut tag = Tag {
            name: self.name()?,
            attributes: Vec::new(),
            closed: false,
        };
        loop {
            match self.blanks()? {
                b'>' => {
                    self.at += 1;
                    return Ok(tag);
                }
                b'/' => {
                    self.at += 1;
                    tag.closed = true;
                    match self.take()? {
                        b'>' => return Ok(tag),
                        _ => return Err(Halt::Broken),
                    }
                }
                _ => {}
            }
            let name = self.name()?;
            if self.blanks()? != b'=' {
                return Err(Halt::Broken);
            }
            self.at += 1;
            let quote = self.blanks()?;
            if quote != b'"' && quote != b'\'' {
                return Err(Halt::Broken);
            }
            self.at += 1;
            // A name that comes again is passed over: many could fill the memory.
            let wanted = wants(&tag.name, &name);
            let wanted =
                wanted.filter(|(n, _)| !tag.attributes.iter().any(|(there, _)| there == n));
            let value = match wanted.map_or(Want::Pass, |(_, want)| want) {
                Want::Pass => {
                    self.rest_of_value(quote)?;
                    None
                }
                Want::Text(most) => Some(self.text(quote, most)?),
                Want::Bytes(most) => Some(self.base64(quote, most, true)?),
                Want::Size(most) => Some(self.base64(quote, most, false)?),
            };
            self.at += 1; // the quote
            tag.attributes
                .extend(wanted.zip(value).map(|((name, _), value)| (name, value)));
        }
    }

    /// Up to the quote, which stays. A `<` is always written as `&lt;` in a value: one means that
    /// a quote is missing, and that this tag has run into the next one.
    fn rest_of_value(&mut self, quote: u8) -> Step<()> {
        match self.run(|b| b == quote || b == b'<', |_| {})? {
            b'<' => Err(Halt::Broken),
            _ => Ok(()),
        }
    }

    fn text(&mut self, quote: u8, most: usize) -> Step<Value> {
        let mut text = Units::default();
        loop {
            let ends = |b| b == quote || b == b'&' || b == b'<';
            let byte = self.run(ends, |piece| {
                if text.bytes.len() + piece.len() <= most {
                    text.push(piece);
                } else {
                    text.long |= !piece.is_empty();
                }
            })?;
            if text.long {
                self.rest_of_value(quote)?;
                return Ok(Value::TooLong);
            }
            match byte {
                b'<' => return Err(Halt::Broken),
                b'&' => {
                    let reference = self.reference()?;
                    text.refer(&reference);
                    text.long = text.bytes.len() > most;
                }
                _ => {
                    // What is no letter grows when it is replaced.
                    let text = text.end();
                    return Ok(match text.len() <= most {
                        true => Value::Text(text),
                        false => Value::TooLong,
                    });
                }
            }
        }
    }

    /// Reads `&…;`. What is not one is the text itself.
    fn reference(&mut self) -> Step<Reference> {
        self.at += 1;
        let mut name = String::new();
        loop {
            let byte = self.peek()?;
            if byte == b';' {
                self.at += 1;
                break;
            }
            if name.len() == LONGEST_REFERENCE || !(byte.is_ascii_alphanumeric() || byte == b'#') {
                return Ok(Reference::None(format!("&{name}")));
            }
            name.push(char::from(byte));
            self.at += 1;
        }
        let number = name
            .strip_prefix('#')
            .map(|n| match n.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => n.parse(),
            });
        Ok(match (name.as_str(), number) {
            ("amp", _) => Reference::Code(u32::from(b'&')),
            ("lt", _) => Reference::Code(u32::from(b'<')),
            ("gt", _) => Reference::Code(u32::from(b'>')),
            ("quot", _) => Reference::Code(u32::from(b'"')),
            ("apos", _) => Reference::Code(u32::from(b'\'')),
            (_, Some(Ok(code))) => Reference::Code(code),
            _ => Reference::None(format!("&{name};")),
        })
    }

    /// `keep`: the bytes; otherwise only how many there are, by the same rules.
    fn base64(&mut self, quote: u8, most: u64, keep: bool) -> Step<Value> {
        let mut data = Decoded::new(most, keep);
        loop {
            let ends = |b| b == quote || b == b'&' || b == b'<';
            match self.run(ends, |piece| data.push(piece))? {
                b'<' => return Err(Halt::Broken),
                // A line break in the middle, as some programs write base64.
                b'&' => match self.reference()? {
                    Reference::Code(c) if c < 128 => data.push(&[c as u8]),
                    _ => data.wrong = true,
                },
                _ => return Ok(data.end()),
            }
        }
    }
}

enum Reference {
    Code(u32),
    None(String),
}

/// A text as it grows. An emoji can come as two halves, each a reference of its own.
#[derive(Default)]
struct Units {
    bytes: Vec<u8>,
    first_half: Option<u32>,
    long: bool,
}

impl Units {
    fn char(&mut self, c: char) {
        let mut buffer = [0; 4];
        self.bytes.extend(c.encode_utf8(&mut buffer).as_bytes());
    }

    /// Half an emoji is no character.
    fn lone_half(&mut self) {
        if self.first_half.take().is_some() {
            self.char(REPLACEMENT);
        }
    }

    fn push(&mut self, piece: &[u8]) {
        if !piece.is_empty() {
            self.lone_half();
            self.bytes.extend(piece);
        }
    }

    fn refer(&mut self, reference: &Reference) {
        let code = match reference {
            Reference::None(text) => return self.push(text.as_bytes()),
            Reference::Code(code) => *code,
        };
        match (code, self.first_half) {
            (0xd800..=0xdbff, _) => {
                self.lone_half();
                self.first_half = Some(code);
            }
            (0xdc00..=0xdfff, Some(first)) => {
                self.first_half = None;
                let both = 0x10000 + ((first - 0xd800) << 10) + (code - 0xdc00);
                self.char(char::from_u32(both).unwrap_or(REPLACEMENT));
            }
            _ => {
                self.lone_half();
                self.char(char::from_u32(code).unwrap_or(REPLACEMENT));
            }
        }
    }

    /// Android cuts a text at a zero byte, so it would not be the same text afterwards.
    fn end(mut self) -> String {
        self.lone_half();
        let text = match String::from_utf8(self.bytes) {
            Ok(text) => text,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        };
        match text.contains('\0') {
            true => text.replace('\0', "\u{fffd}"),
            false => text,
        }
    }
}

struct Decoded {
    most: u64,
    keep: bool,
    bytes: Vec<u8>,
    size: u64,
    bits: u32,
    letters: u64,
    /// The first ones, to know the word `null`.
    head: [u8; 4],
    padded: bool,
    wrong: bool,
}

impl Decoded {
    fn new(most: u64, keep: bool) -> Self {
        Decoded {
            most,
            keep,
            bytes: Vec::new(),
            size: 0,
            bits: 0,
            letters: 0,
            head: [0; 4],
            padded: false,
            wrong: false,
        }
    }

    fn byte(&mut self, byte: u32) {
        self.size += 1;
        if self.keep && self.size <= self.most {
            self.bytes.push(byte as u8);
        }
    }

    fn push(&mut self, piece: &[u8]) {
        for &letter in piece {
            let value = BASE64[usize::from(letter)];
            if value >= PADDING {
                match value {
                    PADDING => self.padded = true,
                    BLANK => {}
                    _ => self.wrong = true,
                }
                continue;
            }
            self.wrong |= self.padded;
            if self.letters < 4 {
                self.head[self.letters as usize] = letter;
            }
            self.letters += 1;
            self.bits = self.bits << 6 | u32::from(value);
            if self.letters % 4 == 0 {
                self.byte(self.bits >> 16 & 0xff);
                self.byte(self.bits >> 8 & 0xff);
                self.byte(self.bits & 0xff);
            }
        }
    }

    fn end(mut self) -> Value {
        if self.letters == 4 && &self.head == b"null" {
            return Value::Text("null".into());
        }
        match self.letters % 4 {
            1 => self.wrong = true,
            2 => self.byte(self.bits >> 4 & 0xff),
            3 => {
                self.byte(self.bits >> 10 & 0xff);
                self.byte(self.bits >> 2 & 0xff);
            }
            _ => {}
        }
        match (self.wrong, self.size > self.most, self.keep) {
            (true, ..) => Value::Damaged,
            (_, true, _) => Value::TooLong,
            (.., true) => Value::Bytes(self.bytes),
            (.., false) => Value::Size(self.size),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives one byte at a time: every tag is cut in every place.
    struct OneByte<'a>(&'a [u8]);

    impl Read for OneByte<'_> {
        fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.len().min(1);
            to[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    const OPEN: &str = "a";

    fn wants(_: &str, name: &str) -> Option<(&'static str, Want)> {
        match name {
            "a" => Some((OPEN, Want::Text(100))),
            "d" => Some(("d", Want::Bytes(100))),
            "s" => Some(("s", Want::Size(100))),
            _ => None,
        }
    }

    fn events(xml: &[u8]) -> Result<Vec<Event>> {
        let stop = StopFlag::default();
        let read = |from: &mut dyn Read| {
            let mut tags = Tags::new(from, &stop);
            let mut all = Vec::new();
            while let Some(event) = tags.next(&wants)? {
                all.push(event);
            }
            Ok(all)
        };
        let whole: Result<Vec<Event>> = read(&mut &xml[..]);
        let pieces = read(&mut OneByte(xml));
        assert_eq!(whole.as_ref().ok(), pieces.as_ref().ok());
        whole
    }

    /// The value of the only wanted attribute of the first tag.
    fn value(attribute: &str) -> Value {
        let first = events(format!("<x {attribute}/>").as_bytes())
            .unwrap()
            .remove(0);
        match first {
            Event::Open(mut tag) => tag.attributes.remove(0).1,
            other => panic!("{attribute}: {other:?}"),
        }
    }

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    #[test]
    fn tags_and_what_is_around_them() {
        let xml = b"\xef\xbb\xbf<?xml version='1.0' encoding=\"UTF-8\" standalone='yes' ?>\n<!--Created By X & Y v1 <a> -- on ?> --->\n<?xml-stylesheet href=\"a?b\"?><r z='1' a = \"x>y\"  ><b a='\"' a='again'/> words </r >";
        let open = |name: &str, a: &str, closed: bool| {
            Event::Open(Tag {
                name: name.into(),
                attributes: vec![(OPEN, text(a))],
                closed,
            })
        };
        assert_eq!(
            events(xml).unwrap(),
            [
                open("r", "x>y", false),
                open("b", "\"", true),
                Event::Close("r".into())
            ]
        );
    }

    #[test]
    fn a_text_with_any_letter() {
        for (written, meant) in [
            (
                "\u{1f600} &#55357;&#56832;&#xD83D;&#56832; &#128512;",
                "\u{1f600} \u{1f600}\u{1f600} \u{1f600}",
            ),
            ("&amp;#55357; &lt;&gt;&quot;&apos;", "&#55357; <>\"'"),
            (
                "&#55357;!&#56832; &#55357;&#55357;&#56832;&#55357;",
                "\u{fffd}!\u{fffd} \u{fffd}\u{1f600}\u{fffd}",
            ),
            ("a&#10;b&#9;c&#1;d&#0;e", "a\nb\tc\u{1}d\u{fffd}e"),
            (
                "R&D; &; & &#; &#x; &#1114112; &#123456789;",
                "R&D; &; & &#; &#x; \u{fffd} &#123456789;",
            ),
            ("a\nb", "a\nb"),
        ] {
            assert_eq!(value(&format!("a=\"{written}\"")), text(meant), "{written}");
        }
        let not_utf8 = events(b"<x a='a\xffb'/>").unwrap();
        assert!(matches!(&not_utf8[0], Event::Open(t) if t.attributes[0].1 == text("a\u{fffd}b")));
    }

    #[test]
    fn a_value_has_a_limit() {
        let long = |n: usize| "x".repeat(n);
        assert_eq!(value(&format!("a='{}'", long(100))), text(&long(100)));
        assert_eq!(value(&format!("a='{}'", long(101))), Value::TooLong);
        assert_eq!(value(&format!("a='{}&amp;'", long(100))), Value::TooLong);
        let after = events(format!("<x a='{}&amp;z' s='AAAA'/><y a='1'/>", long(500)).as_bytes());
        let after = after.unwrap();
        assert!(matches!(&after[0], Event::Open(t) if t.attributes[1].1 == Value::Size(3)));
        assert!(matches!(&after[1], Event::Open(t) if t.attributes[0].1 == text("1")));
    }

    /// What is no letter becomes one of three bytes, and that is the length that counts.
    #[test]
    fn a_value_cannot_grow_over_its_limit() {
        let of = |inside: &[u8]| {
            let xml = [b"<a t='", inside, b"'/>"].concat();
            let (mut from, stop) = (&xml[..], StopFlag::default());
            let want = |_: &str, _: &str| Some(("t", Want::Text(9)));
            let Ok(Some(Event::Open(mut tag))) = Tags::new(&mut from, &stop).next(&want) else {
                panic!()
            };
            tag.attributes.remove(0).1
        };
        assert_eq!(of(b"\xff\xff\xff"), Value::Text("\u{fffd}".repeat(3)));
        assert_eq!(of(b"\xff\xff\xff\xff"), Value::TooLong);
        assert_eq!(of(b"&#0;&#0;&#0;"), Value::Text("\u{fffd}".repeat(3)));
        assert_eq!(of(b"&#0;&#0;&#0;\0"), Value::TooLong);
        assert_eq!(of(b"123456789"), Value::Text("123456789".into()));
    }

    #[test]
    fn base64_as_other_programs_write_it() {
        for (written, meant) in [
            ("Zm9v", "foo"),
            ("Zm8=", "fo"),
            ("Zg==", "f"),
            ("Zg", "f"),
            ("Zm\n9v&#10;Zg==", "foof"),
            ("", ""),
        ] {
            assert_eq!(
                value(&format!("d='{written}'")),
                Value::Bytes(meant.into()),
                "{written}"
            );
            assert_eq!(
                value(&format!("s='{written}'")),
                Value::Size(meant.len() as u64)
            );
        }
        for name in ["d", "s"] {
            let of = |written: &str| value(&format!("{name}='{written}'"));
            assert_eq!(of("null"), text("null"));
            for damaged in ["%%%", "Zm9vZ", "Zg==Zg==", "Zm9v&lt;", "Zm9v&nbsp;"] {
                assert_eq!(of(damaged), Value::Damaged, "{damaged}");
            }
            assert_eq!(of(&"AAAA".repeat(34)), Value::TooLong);
        }
    }

    /// Damage costs the tag it is in, and no other.
    #[test]
    fn a_broken_tag_leaves_the_next_ones() {
        for broken in [
            "<x a='1 b='2'/>",
            "<x a='1'b/>",
            "<x a/>",
            "<x a=1/>",
            "<x / >",
            "<x a='1",
            "<>",
            "< x>",
            "</ >",
            "<x a='R&",
        ] {
            let all = events(format!("{broken}<y a='1'/>").as_bytes()).unwrap();
            let last = all.last().unwrap();
            assert!(
                matches!(last, Event::Open(t) if t.name == "y"),
                "{broken}: {all:?}"
            );
            assert_eq!(all[0], Event::Broken, "{broken}");
        }
        let long = format!("<{}/><x {}='1'/><y/>", "n".repeat(65), "n".repeat(65));
        let all = events(long.as_bytes()).unwrap();
        assert_eq!(all[..2], [Event::Broken, Event::Broken]);
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn a_file_that_ends_early_has_no_more_tags() {
        let whole = "<r><b a='1'/><b a='2'/></r>";
        for end in 0..whole.len() {
            let all = events(&whole.as_bytes()[..end]).unwrap();
            assert!(!all.contains(&Event::Broken), "{end}: {all:?}");
            assert!(!all.contains(&Event::Close("r".into())));
        }
    }

    /// Names for texts, each with ten of the one before, would fill the memory.
    #[test]
    fn a_document_type_is_refused() {
        for start in [
            "<!DOCTYPE r [<!ENTITY a \"b\">]>",
            "<![CDATA[x]]>",
            "<!-x-->",
            "<r><!DOCTYPE r>",
            "<r><![CDATA[x]]>",
        ] {
            let e = events(format!("{start}<r/>").as_bytes()).unwrap_err();
            assert!(e.to_string().contains("document type"), "{start}: {e}");
        }
    }

    /// Endless data in an attribute that nobody wants, or that is too long, takes no memory: the
    /// buffer has one piece.
    #[test]
    fn a_long_value_does_not_fill_the_memory() {
        for name in ["z", "a", "d", "s"] {
            let start = format!("<x {name}='");
            let mut from = start
                .as_bytes()
                .chain(std::io::repeat(b'A').take(50_000_000));
            let mut from = (&mut from).chain(&b"'/>"[..]);
            let stop = StopFlag::default();
            let mut tags = Tags::new(&mut from, &stop);
            let event = tags.next(&wants).unwrap().unwrap();
            assert!(tags.buffer.capacity() <= PIECE);
            let Event::Open(tag) = event else {
                panic!("{name}")
            };
            assert!(
                tag.attributes.iter().all(|(_, v)| *v == Value::TooLong),
                "{name}"
            );
        }
    }

    /// A drive that fails for a moment: what it held is missing, so nobody may read on.
    #[test]
    fn an_error_of_the_drive_ends_the_reading_wherever_it_comes() {
        struct FailsOnce<'a>(&'a [u8], bool);
        impl Read for FailsOnce<'_> {
            fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() && !self.1 {
                    self.1 = true;
                    return Err(std::io::Error::other("the drive"));
                }
                self.0.read(to)
            }
        }
        let xml = b"<?xml version='1.0'?><!-- x --><smses count='1'><sms body='a'/></smses>";
        for at in 0..xml.len() {
            let mut from = FailsOnce(&xml[..at], false).chain(&xml[at..]);
            let stop = StopFlag::default();
            let mut tags = Tags::new(&mut from, &stop);
            let ended = loop {
                match tags.next(&|_, _| None) {
                    Ok(Some(_)) => {}
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(e),
                }
            };
            assert!(matches!(ended, Err(Error::Io(_))), "{at}: {ended:?}");
        }
    }

    #[test]
    fn a_stop_ends_the_reading_in_the_middle_of_a_value() {
        let stop = StopFlag::default();
        struct Stops<'a>(&'a StopFlag, u32);
        impl Read for Stops<'_> {
            fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
                self.1 += 1;
                assert!(self.1 <= 3, "read on after the stop");
                if self.1 == 3 {
                    self.0.stop();
                }
                to.fill(if self.1 == 1 { b' ' } else { b'x' });
                to[..5].copy_from_slice(if self.1 == 1 { b"<x a=" } else { b"xxxxx" });
                if self.1 == 1 {
                    to[5] = b'"';
                }
                Ok(to.len())
            }
        }
        let mut from = Stops(&stop, 0);
        let mut tags = Tags::new(&mut from, &stop);
        assert!(matches!(tags.next(&wants), Err(Error::Stopped)));
    }
}
