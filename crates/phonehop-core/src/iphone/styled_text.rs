//! The text of a message with its attributes, as Apple's old `NSArchiver` writes it (a
//! "typedstream"). Newer iPhones keep the text nowhere else.
//!
//! A stream is an object in an object: a type, then a value of that type, and so on. What was
//! written once, a string or an object, is named by its number from then on. A message may come
//! from anyone, so nothing here goes by what a stream says of its own size.

use std::borrow::Cow;
use std::collections::HashSet;

/// How each of them begins.
const HEAD: &[u8] = b"\x04\x0bstreamtyped\x81\xe8\x03";
/// No message is that long, with all that belongs to its text. Its objects take some 30 times
/// as much in memory.
const MOST_BYTES: usize = 1024 * 1024;
/// Objects in objects. A message has about five.
const MOST_LEVELS: usize = 64;
/// How long a list of types may be. Apple's longest here is "{_NSRange=QQ}".
const MOST_TYPES: usize = 64;

// The first byte of a value, unless it is a small number.
const TWO_BYTES: u8 = 0x81;
const FOUR_BYTES: u8 = 0x82;
const REAL: u8 = 0x83;
const NEW: u8 = 0x84;
const NONE: u8 = 0x85;
const END: u8 = 0x86;
const EIGHT_BYTES: u8 = 0x87;
/// The number that names the first string, and the first object. No smaller one fits a byte.
const FIRST: i64 = -110;

const TEXTS: [&[u8]; 2] = [b"NSString", b"NSMutableString"];
const ATTRIBUTES: [&[u8]; 2] = [b"NSDictionary", b"NSMutableDictionary"];
/// The attribute that stands for a file.
const FILE_NAME: &str = "__kIMFileTransferGUIDAttributeName";

#[derive(Debug, PartialEq)]
pub struct StyledText<'a> {
    pub text: Cow<'a, str>,
    /// What the files in it are called in the database, in the order of the text.
    pub files: Vec<&'a str>,
}

/// None: there is no text in it that phonehop can read. A damaged one is read up to its damage.
pub fn read(bytes: &[u8]) -> Option<StyledText<'_>> {
    let mut r = Reader {
        left: bytes[..bytes.len().min(MOST_BYTES)].strip_prefix(HEAD)?,
        strings: Vec::new(),
        objects: Vec::new(),
    };
    let mut pieces = Vec::new();
    // First the text. Then each piece of it has the number of its attributes and a length, and
    // the attributes follow the first time that a number comes.
    let _damage = r.root(&mut pieces);
    let mut pieces = pieces.iter().filter_map(|p| match p {
        Value::Object(at) => Some(*at),
        _ => None,
    });
    let text = r.objects.get(pieces.next()?)?.text()?;
    // Many pieces can name the same attributes, and many attributes the same name: each is
    // looked at once.
    let (mut attributes, mut names, mut seen) = (HashSet::new(), HashSet::new(), HashSet::new());
    let mut files = Vec::new();
    for at in pieces.filter(|at| attributes.insert(*at)) {
        let Some(name) = r.file_of(at).filter(|name| names.insert(*name)) else {
            continue;
        };
        let name = r.objects.get(name).and_then(Object::text);
        let name = name.and_then(|n| std::str::from_utf8(n).ok());
        files.extend(name.filter(|n| seen.insert(*n)));
    }
    Some(StyledText {
        text: String::from_utf8_lossy(text),
        files,
    })
}

/// Only what a text and the names of its files are made of.
enum Value<'a> {
    Text(&'a [u8]),
    /// Its number.
    Object(usize),
    Nothing,
}

enum Object<'a> {
    Class(&'a [u8]),
    Is(&'a [u8], Vec<Value<'a>>),
    /// One that has begun, or a string of C.
    Other,
}

impl<'a> Object<'a> {
    fn text(&self) -> Option<&'a [u8]> {
        match self {
            Object::Is(class, values) if TEXTS.contains(class) => match values.first() {
                Some(Value::Text(t)) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }
}

struct Reader<'a> {
    left: &'a [u8],
    strings: Vec<&'a [u8]>,
    objects: Vec<Object<'a>>,
}

impl<'a> Reader<'a> {
    /// The number of the name of the file, if these attributes are of one. Names and values take
    /// turns.
    fn file_of(&self, attributes: usize) -> Option<usize> {
        let Object::Is(class, values) = self.objects.get(attributes)? else {
            return None;
        };
        let mut pairs = values
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|pair| match pair {
                [Value::Object(name), Value::Object(value)] => Some((*name, *value)),
                _ => None,
            });
        let is_of_file = |at: usize| {
            let name = self.objects.get(at).and_then(Object::text);
            name == Some(FILE_NAME.as_bytes())
        };
        let (_, value) = pairs.find(|(name, _)| is_of_file(*name))?;
        ATTRIBUTES.contains(class).then_some(value)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (taken, left) = self.left.split_at_checked(n)?;
        self.left = left;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    /// The number that begins with `first`.
    fn number(&mut self, first: u8) -> Option<i64> {
        Some(match first {
            TWO_BYTES => i16::from_le_bytes(self.take(2)?.try_into().ok()?).into(),
            FOUR_BYTES => i32::from_le_bytes(self.take(4)?.try_into().ok()?).into(),
            EIGHT_BYTES => i64::from_le_bytes(self.take(8)?.try_into().ok()?),
            small => Some(i64::from(small as i8)).filter(|n| *n >= FIRST)?,
        })
    }

    /// The place of what the number that begins with `first` names.
    fn named(&mut self, first: u8) -> Option<usize> {
        usize::try_from(self.number(first)?.checked_sub(FIRST)?).ok()
    }

    /// Its length, then the text.
    fn text(&mut self) -> Option<&'a [u8]> {
        let first = self.byte()?;
        let length = self.number(first)?;
        self.take(usize::try_from(length).ok()?)
    }

    /// The string that begins with `first`: a new one, or one that was there. The inner None:
    /// there is none.
    fn string(&mut self, first: u8) -> Option<Option<&'a [u8]>> {
        match first {
            NONE => Some(None),
            NEW => {
                let text = self.text()?;
                self.strings.push(text);
                Some(Some(text))
            }
            first => {
                let at = self.named(first)?;
                self.strings.get(at).copied().map(Some)
            }
        }
    }

    /// The name of a class. Those that it comes from follow it, up to one that was there.
    fn class(&mut self) -> Option<&'a [u8]> {
        let mut name = None;
        loop {
            match self.byte()? {
                NONE => return name,
                NEW => {
                    let first = self.byte()?;
                    let new = self.string(first)??;
                    let version = self.byte()?;
                    self.number(version)?;
                    self.objects.push(Object::Class(new));
                    name.get_or_insert(new);
                }
                first => {
                    let at = self.named(first)?;
                    let Object::Class(known) = self.objects.get(at)? else {
                        return None;
                    };
                    return name.or(Some(known));
                }
            }
        }
    }

    /// The values of the outermost object, as far as they can be read.
    fn root(&mut self, values: &mut Vec<Value<'a>>) -> Option<()> {
        let first = self.byte()?;
        if self.string(first)?? != b"@" || self.byte()? != NEW {
            return None;
        }
        self.objects.push(Object::Other);
        self.class()?;
        self.values(0, values)
    }

    /// Up to the end of an object.
    fn values(&mut self, level: usize, values: &mut Vec<Value<'a>>) -> Option<()> {
        loop {
            match self.byte()? {
                END => return Some(()),
                first => {
                    let types = self.string(first)??;
                    self.group(types, level, values)?;
                }
            }
        }
    }

    fn object(&mut self, level: usize) -> Option<Value<'a>> {
        match self.byte()? {
            NONE => Some(Value::Nothing),
            NEW if level == MOST_LEVELS => None,
            NEW => {
                let at = self.objects.len();
                self.objects.push(Object::Other);
                let class = self.class()?;
                let mut inside = Vec::new();
                self.values(level, &mut inside)?;
                self.objects[at] = Object::Is(class, inside);
                Some(Value::Object(at))
            }
            first => self.named(first).map(Value::Object),
        }
    }

    /// One value for each of these types.
    fn group(&mut self, types: &[u8], level: usize, values: &mut Vec<Value<'a>>) -> Option<()> {
        if types.len() > MOST_TYPES {
            return None;
        }
        let mut types = types.iter();
        while let Some(of_type) = types.next() {
            match of_type {
                b'@' => values.push(self.object(level + 1)?),
                b'+' => values.push(Value::Text(self.text()?)),
                b'c' | b'C' | b'B' => {
                    self.byte()?;
                }
                b's' | b'S' | b'i' | b'I' | b'l' | b'L' | b'q' | b'Q' => {
                    let first = self.byte()?;
                    self.number(first)?;
                }
                b'f' | b'd' => match self.byte()? {
                    REAL => {
                        self.take(if *of_type == b'f' { 4 } else { 8 })?;
                    }
                    whole => {
                        self.number(whole)?;
                    }
                },
                b'*' => match self.byte()? {
                    NONE => {}
                    NEW => {
                        let first = self.byte()?;
                        self.string(first)?;
                        self.objects.push(Object::Other);
                    }
                    first => {
                        self.named(first)?;
                    }
                },
                // "[12c]": so many bytes.
                b'[' => {
                    let rest = types.as_slice();
                    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
                    let length = std::str::from_utf8(&rest[..digits]).ok()?;
                    self.take(length.parse().ok()?)?;
                    types = rest[digits..].strip_prefix(b"c]")?.iter();
                }
                // "{_NSRange=QQ}": a name, and the types in it.
                b'{' => {
                    types.find(|b| **b == b'=')?;
                }
                b'}' => {}
                _ => return None,
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "\u{fffc}text 0 ünï 👋🏽 ", as macOS's `NSArchiver` writes it. The first letter is the file
    /// "at_0_FILE0"; the others have a value of every kind that it knows.
    const EVERY_KIND: &str = "\
        040b73747265616d747970656481e803840140848484194e534d757461626c6541747472696275746564\
        537472696e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085\
        928484840f4e534d757461626c65537472696e67018484084e53537472696e67019584012b19efbfbc74\
        657874203020c3bc6ec3af20f09f918bf09f8fbd2086840269490101928484840c4e5344696374696f6e\
        61727900958401690292849898225f5f6b494d46696c655472616e736665724755494441747472696275\
        74654e616d6586928498980a61745f305f46494c453086928498981d5f5f6b494d4d6573736167655061\
        72744174747269627574654e616d658692848484084e534e756d626572008484074e5356616c75650095\
        84012a849b9b00868699021092849a9b099284989806646f75626c658692849f9e848401649f83000000\
        000000e03f86928498981e5f5f6b494d4461746144657465637465644174747269627574654e616d6586\
        92848484064e534461746100959b0584045b35635d626c6f62308692849898046c6f6e678692849f9e84\
        840171a28700f2052a01000000869284989804646174658692848484064e534461746500959f828537b0\
        c586928498980572616e6765869284a09e84840d7b5f4e5352616e67653d51517da4010286929d929e92\
        8498980561727261798692848484074e53417272617900959b0192849898017886869284989805656d70\
        7479869284a89b0084045b30635d869284989804626f6f6c8692849f9e84840163a701868686";

    fn bytes(hex: &str) -> Vec<u8> {
        let pairs = (0..hex.len()).step_by(2);
        pairs
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Writes as `NSArchiver` does: what it has written once, it names by its number.
    #[derive(Default)]
    struct Archive {
        bytes: Vec<u8>,
        strings: Vec<String>,
        objects: usize,
        classes: Vec<(String, usize)>,
    }

    impl Archive {
        fn number(&mut self, n: i64) {
            match n {
                -110..=127 => self.bytes.push(n as u8),
                -32_768..=32_767 => {
                    self.bytes.push(0x81);
                    self.bytes.extend((n as i16).to_le_bytes());
                }
                _ => {
                    self.bytes.push(0x82);
                    self.bytes.extend((n as i32).to_le_bytes());
                }
            }
        }

        fn string(&mut self, s: &str) {
            if let Some(at) = self.strings.iter().position(|known| known == s) {
                return self.number(at as i64 + FIRST);
            }
            self.strings.push(s.into());
            self.bytes.push(0x84);
            self.text(s);
        }

        fn text(&mut self, s: &str) {
            self.number(s.len() as i64);
            self.bytes.extend(s.as_bytes());
        }

        /// The start of a new object. `classes`: its own, then those it comes from, each with its
        /// version.
        fn object(&mut self, classes: &[(&str, i64)]) {
            self.string("@");
            self.bytes.push(0x84);
            self.objects += 1;
            for (name, version) in classes {
                if let Some((_, at)) = self.classes.iter().find(|(known, _)| known == name) {
                    let at = *at as i64;
                    return self.number(at + FIRST);
                }
                self.bytes.push(0x84);
                self.string(name);
                self.number(*version);
                self.classes.push((name.to_string(), self.objects));
                self.objects += 1;
            }
            self.bytes.push(0x85);
        }

        fn end(&mut self) {
            self.bytes.push(0x86);
        }

        fn ns_string(&mut self, s: &str) {
            self.object(&[("NSString", 1), ("NSObject", 0)]);
            self.string("+");
            self.text(s);
            self.end();
        }

        /// A text up to its first attributes.
        fn new(text: &str) -> Archive {
            let mut a = Archive {
                bytes: HEAD.to_vec(),
                ..Archive::default()
            };
            a.object(&[("NSAttributedString", 0), ("NSObject", 0)]);
            a.ns_string(text);
            a
        }

        /// Attributes that name a file.
        fn file(&mut self, name: &str) {
            self.object(&[("NSDictionary", 0), ("NSObject", 0)]);
            self.string("i");
            self.number(1);
            self.ns_string(FILE_NAME);
            self.ns_string(name);
            self.end();
        }

        fn done(mut self) -> Vec<u8> {
            self.end();
            self.bytes
        }
    }

    #[test]
    fn a_text_with_values_of_every_kind() {
        let whole = bytes(EVERY_KIND);
        let t = read(&whole).unwrap();
        assert_eq!(t.text, "\u{fffc}text 0 ünï 👋🏽 ");
        assert_eq!(t.files, ["at_0_FILE0"]);
    }

    /// From the 111th on the number of an object takes more than a byte's first half, and from
    /// the 239th on more than a byte.
    #[test]
    fn a_long_message_with_many_files() {
        let mut a = Archive::new("Look");
        let names: Vec<String> = (0..500).map(|i| format!("at_{i}")).collect();
        for name in &names {
            a.file(name);
        }
        let whole = a.done();
        let t = read(&whole).unwrap();
        assert_eq!(t.text, "Look");
        assert_eq!(t.files, names);
    }

    /// Any cut and any changed byte gives some text or none, never a panic.
    #[test]
    fn a_damaged_text_is_no_panic() {
        let whole = bytes(EVERY_KIND);
        for i in 0..whole.len() {
            read(&whole[..i]);
            for with in [
                0, 1, 0x7f, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x92, 0xff,
            ] {
                let mut other = whole.clone();
                other[i] = with;
                read(&other);
            }
        }
    }

    /// What comes before the damage counts: often it is all of the text.
    #[test]
    fn a_text_is_read_up_to_its_damage() {
        let mut a = Archive::new("Hello");
        a.file("first");
        let good = a.bytes.len();
        a.file("second");
        let whole = a.done();
        let t = read(&whole[..good + 5]).unwrap();
        assert_eq!((t.text.as_ref(), t.files), ("Hello", vec!["first"]));
        assert!(read(b"").is_none());
        assert!(read(HEAD).is_none());
        assert!(read(b"bplist00").is_none());
    }

    /// Whether the file behind `odd` is found.
    fn goes_on_after(odd: impl FnOnce(&mut Archive)) -> bool {
        let mut a = Archive::new("Hello");
        odd(&mut a);
        a.file("behind it");
        let whole = a.done();
        let t = read(&whole).unwrap();
        assert_eq!(t.text, "Hello");
        !t.files.is_empty()
    }

    /// Each level needs three bytes of the message, and a piece of the stack of the program.
    #[test]
    fn objects_in_objects_have_an_end() {
        let nested = |levels: usize| {
            goes_on_after(|a| {
                let class = [("NSArray", 0), ("NSObject", 0)];
                (0..levels).for_each(|_| a.object(&class));
                (0..levels).for_each(|_| a.end());
            })
        };
        // The message itself is the first level.
        assert!(nested(MOST_LEVELS - 1));
        assert!(!nested(MOST_LEVELS));
        assert!(!nested(200_000));
    }

    /// A type can say that a value takes no bytes. A long list of such, named over and over,
    /// would keep phonehop busy for hours.
    #[test]
    fn a_list_of_types_has_an_end() {
        let types = |n: usize| {
            goes_on_after(|a| {
                let types = "[0c]".repeat(n);
                (0..100).for_each(|_| a.string(&types));
            })
        };
        assert!(types(MOST_TYPES / 4));
        assert!(!types(MOST_TYPES / 4 + 1));
        assert!(!types(100_000));
        for odd in [
            "[100000@]",
            "[9[9[9c]]]",
            "(?=i)",
            "^i",
            "[c]",
            "[5",
            "{a",
            "?",
        ] {
            assert!(!goes_on_after(|a| a.string(odd)), "{odd}");
        }
    }

    /// Each object of a few bytes takes many times that in memory.
    #[test]
    fn only_the_start_of_a_huge_one_is_read() {
        let filled = |n: usize| {
            goes_on_after(|a| {
                a.string(&format!("[{n}c]"));
                a.bytes.extend(vec![0; n]);
            })
        };
        assert!(filled(MOST_BYTES / 2));
        assert!(!filled(MOST_BYTES));
    }

    /// The same attributes, or the same long name, named by many pieces of a text.
    #[test]
    fn a_file_is_there_once() {
        let mut a = Archive::new("Hello");
        let attributes = a.objects as i64;
        a.file("one");
        for _ in 0..100 {
            a.string("@");
            a.number(attributes + FIRST);
        }
        let whole = a.done();
        assert_eq!(read(&whole).unwrap().files, ["one"]);
    }

    /// 400,000 pieces of a text with the same attributes, a list as long; or 50,000 attributes
    /// with one name of half a megabyte. Looked at each time, they would take minutes.
    #[test]
    fn what_many_pieces_name_is_looked_at_once() {
        let started = std::time::Instant::now();
        let many = "@".repeat(MOST_TYPES);
        let mut a = Archive::new("Hello");
        let attributes = a.objects as i64;
        a.object(&[("NSDictionary", 0), ("NSObject", 0)]);
        for list in 0..2 {
            for _ in 0..400_000 / MOST_TYPES {
                a.string(&many);
                // The text, over and over; then the attributes, over and over.
                let named = if list == 0 { 3 } else { attributes };
                (0..MOST_TYPES).for_each(|_| a.number(named + FIRST));
            }
            if list == 0 {
                a.end();
            }
        }
        assert!(a.bytes.len() < MOST_BYTES);
        assert!(read(&a.done()).unwrap().files.is_empty());

        let mut a = Archive::new("Hello");
        let name = "a".repeat(MOST_BYTES / 2);
        let key = a.objects as i64 + 3;
        a.file(&name);
        for _ in 0..50_000 {
            a.object(&[("NSDictionary", 0), ("NSObject", 0)]);
            a.string("@@");
            a.number(key - 1 + FIRST);
            a.number(key + FIRST);
            a.end();
        }
        assert!(a.bytes.len() < MOST_BYTES);
        assert_eq!(read(&a.done()).unwrap().files, [name]);
        assert!(started.elapsed().as_secs() < 20);
    }
}
