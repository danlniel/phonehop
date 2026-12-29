//! Apple's property lists, binary and XML. A list may come from anyone, so its depth and the
//! number of its values are limited.

use std::collections::BTreeMap;

use crate::{Error, Result, base64, xml};

/// Seconds from 1970 to 2001, where Apple's dates begin.
pub const APPLE_EPOCH: i64 = 978_307_200;
const MAX_DEPTH: usize = 64;
/// A small file can name one large value over and over, so each time counts, and each 64 bytes of
/// a text.
const MAX_VALUES: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    /// Seconds since 1970.
    Date(i64),
    Data(Vec<u8>),
    Text(String),
    Array(Vec<Value>),
    Dict(BTreeMap<String, Value>),
    /// In an archive of objects: the number of another one.
    Uid(usize),
}

impl Value {
    /// What a dictionary has under this name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Dict(d) => d.get(name),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn data(&self) -> Option<&[u8]> {
        match self {
            Value::Data(d) => Some(d),
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
}

fn damaged() -> Error {
    Error::Format("a property list is damaged".into())
}

pub fn read(bytes: &[u8]) -> Result<Value> {
    if bytes.starts_with(b"bplist00") {
        return Binary::read(bytes);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| damaged())?;
    // Before it: a declaration and a document type, which say nothing.
    let start = text.find("<plist").ok_or_else(damaged)?;
    let document = xml::parse(&text[start..]).map_err(|_| damaged())?;
    let first = document.root.elements().next().ok_or_else(damaged)?;
    from_xml(first)
}

fn from_xml(e: &xml::Element) -> Result<Value> {
    let text = e.text();
    let text = text.trim();
    Ok(match e.name.as_str() {
        "dict" => {
            let mut dict = BTreeMap::new();
            let mut inside = e.elements();
            while let Some(key) = inside.next() {
                let value = inside.next().ok_or_else(damaged)?;
                dict.insert(key.text(), from_xml(value)?);
            }
            Value::Dict(dict)
        }
        "array" => Value::Array(e.elements().map(from_xml).collect::<Result<_>>()?),
        "string" => Value::Text(e.text()),
        "integer" => Value::Int(text.parse().map_err(|_| damaged())?),
        "real" => Value::Real(text.parse().map_err(|_| damaged())?),
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "date" => {
            let at: jiff::Timestamp = text.parse().map_err(|_| damaged())?;
            Value::Date(at.as_second())
        }
        "data" => {
            let letters: String = text.split_whitespace().collect();
            Value::Data(base64::decode(&letters).ok_or_else(damaged)?)
        }
        _ => return Err(damaged()),
    })
}

/// A number of up to 8 bytes, the largest digit first.
fn number(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b))
}

struct Binary<'a> {
    bytes: &'a [u8],
    /// Where each object begins.
    table: &'a [u8],
    offset_size: usize,
    ref_size: usize,
    left: usize,
}

impl<'a> Binary<'a> {
    fn read(bytes: &'a [u8]) -> Result<Value> {
        let trailer = bytes.len().checked_sub(32).ok_or_else(damaged)?;
        let t = &bytes[trailer..];
        let (offset_size, ref_size) = (usize::from(t[6]), usize::from(t[7]));
        let place = |at: usize| usize::try_from(number(&t[at..at + 8])).map_err(|_| damaged());
        let (count, top, table) = (place(8)?, place(16)?, place(24)?);
        let sizes = 1..=8;
        if !sizes.contains(&offset_size) || !sizes.contains(&ref_size) {
            return Err(damaged());
        }
        let end = count
            .checked_mul(offset_size)
            .and_then(|n| n.checked_add(table));
        let table = end.and_then(|end| bytes[..trailer].get(table..end));
        let mut list = Binary {
            bytes: &bytes[..trailer],
            table: table.ok_or_else(damaged)?,
            offset_size,
            ref_size,
            left: MAX_VALUES,
        };
        list.object(top, 0)
    }

    fn take(&self, at: usize, len: usize) -> Result<&'a [u8]> {
        let end = at.checked_add(len).ok_or_else(damaged)?;
        self.bytes.get(at..end).ok_or_else(damaged)
    }

    /// The length of what begins at `at`, and where its content begins.
    fn length(&self, at: usize) -> Result<(usize, usize)> {
        let low = self.take(at, 1)?[0] & 0x0f;
        if low < 0x0f {
            return Ok((usize::from(low), at + 1));
        }
        let kind = self.take(at + 1, 1)?[0];
        let size = 1usize << (kind & 0x0f);
        if kind >> 4 != 1 || size > 8 {
            return Err(damaged());
        }
        let len = number(self.take(at + 2, size)?);
        Ok((usize::try_from(len).map_err(|_| damaged())?, at + 2 + size))
    }

    fn spend(&mut self, values: usize) -> Result<()> {
        self.left = self.left.checked_sub(values).ok_or_else(damaged)?;
        Ok(())
    }

    fn refs(&self, at: usize, count: usize) -> Result<Vec<usize>> {
        let len = count.checked_mul(self.ref_size).ok_or_else(damaged)?;
        let refs = self.take(at, len)?.chunks(self.ref_size);
        refs.map(|r| usize::try_from(number(r)).map_err(|_| damaged()))
            .collect()
    }

    fn object(&mut self, which: usize, depth: usize) -> Result<Value> {
        self.spend(1)?;
        let at = which.checked_mul(self.offset_size).ok_or_else(damaged)?;
        let at = self
            .table
            .get(at..at + self.offset_size)
            .ok_or_else(damaged)?;
        let at = usize::try_from(number(at)).map_err(|_| damaged())?;
        let marker = self.take(at, 1)?[0];
        if depth > MAX_DEPTH {
            return Err(damaged());
        }
        let size = 1usize << (marker & 0x0f);
        Ok(match marker >> 4 {
            0 => match marker {
                8 => Value::Bool(false),
                9 => Value::Bool(true),
                _ => Value::Null,
            },
            // Of 16 bytes, which nobody needs, the last 8 count.
            1 if size <= 16 => {
                let digits = self.take(at + 1, size)?;
                Value::Int(number(&digits[size.saturating_sub(8)..]) as i64)
            }
            2 if size == 4 => {
                let bits = number(self.take(at + 1, 4)?) as u32;
                Value::Real(f32::from_bits(bits).into())
            }
            2 if size == 8 => Value::Real(f64::from_bits(number(self.take(at + 1, 8)?))),
            3 if size == 8 => {
                let secs = f64::from_bits(number(self.take(at + 1, 8)?));
                Value::Date((secs as i64).saturating_add(APPLE_EPOCH))
            }
            4 => {
                let (len, at) = self.length(at)?;
                self.spend(len / 64)?;
                Value::Data(self.take(at, len)?.to_vec())
            }
            5 => {
                let (len, at) = self.length(at)?;
                self.spend(len / 64)?;
                Value::Text(String::from_utf8_lossy(self.take(at, len)?).into_owned())
            }
            6 => {
                let (len, at) = self.length(at)?;
                self.spend(len / 32)?;
                let bytes = self.take(at, len.checked_mul(2).ok_or_else(damaged)?)?;
                let units = bytes.chunks(2).map(|c| number(c) as u16);
                let letters = char::decode_utf16(units);
                Value::Text(letters.map(|c| c.unwrap_or('\u{fffd}')).collect())
            }
            8 => {
                let id = number(self.take(at + 1, usize::from(marker & 0x0f) + 1)?);
                Value::Uid(usize::try_from(id).map_err(|_| damaged())?)
            }
            // A list, or a set.
            0xa | 0xc => {
                let (count, at) = self.length(at)?;
                let refs = self.refs(at, count)?;
                let values = refs.into_iter().map(|r| self.object(r, depth + 1));
                Value::Array(values.collect::<Result<_>>()?)
            }
            0xd => {
                let (count, at) = self.length(at)?;
                let refs = self.refs(at, count.checked_mul(2).ok_or_else(damaged)?)?;
                let (keys, values) = refs.split_at(count);
                let mut dict = BTreeMap::new();
                for (key, value) in keys.iter().zip(values) {
                    let Value::Text(key) = self.object(*key, depth + 1)? else {
                        return Err(damaged());
                    };
                    dict.insert(key, self.object(*value, depth + 1)?);
                }
                Value::Dict(dict)
            }
            _ => return Err(damaged()),
        })
    }
}

/// Writes binary lists, for the backups that tests make.
#[cfg(any(test, feature = "fake"))]
pub fn write(value: &Value) -> Vec<u8> {
    fn length(kind: u8, len: usize) -> Vec<u8> {
        match u8::try_from(len) {
            Ok(n) if n < 15 => vec![kind << 4 | n],
            _ => {
                let mut out = vec![kind << 4 | 0x0f, 0x12];
                out.extend((len as u32).to_be_bytes());
                out
            }
        }
    }
    fn add(value: &Value, objects: &mut Vec<Vec<u8>>) -> usize {
        let at = objects.len();
        objects.push(Vec::new());
        let mut refs = |kind: u8, len: usize, inside: Vec<&Value>| {
            let mut out = length(kind, len);
            for v in inside {
                out.extend((add(v, objects) as u32).to_be_bytes());
            }
            out
        };
        objects[at] = match value {
            Value::Null => vec![0],
            Value::Bool(b) => vec![8 + u8::from(*b)],
            Value::Int(n) => [vec![0x13], n.to_be_bytes().to_vec()].concat(),
            Value::Real(r) => [vec![0x23], r.to_be_bytes().to_vec()].concat(),
            Value::Date(secs) => {
                let secs = (secs - APPLE_EPOCH) as f64;
                [vec![0x33], secs.to_be_bytes().to_vec()].concat()
            }
            Value::Data(d) => [length(4, d.len()), d.clone()].concat(),
            Value::Text(t) => {
                let units: Vec<u16> = t.encode_utf16().collect();
                let bytes = units.iter().flat_map(|u| u.to_be_bytes()).collect();
                [length(6, units.len()), bytes].concat()
            }
            Value::Uid(n) => [vec![0x83], (*n as u32).to_be_bytes().to_vec()].concat(),
            Value::Array(a) => refs(0xa, a.len(), a.iter().collect()),
            Value::Dict(d) => {
                let keys: Vec<Value> = d.keys().map(|k| Value::Text(k.clone())).collect();
                refs(0xd, d.len(), keys.iter().chain(d.values()).collect())
            }
        };
        at
    }
    let mut objects = Vec::new();
    add(value, &mut objects);
    let mut out = b"bplist00".to_vec();
    let mut offsets = Vec::new();
    for object in &objects {
        offsets.extend((out.len() as u32).to_be_bytes());
        out.extend(object);
    }
    let table = out.len() as u64;
    out.extend(offsets);
    out.extend([0, 0, 0, 0, 0, 0, 4, 4]);
    for n in [objects.len() as u64, 0, table] {
        out.extend(n.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(entries: &[(&str, Value)]) -> Value {
        let entries = entries.iter().map(|(k, v)| (k.to_string(), v.clone()));
        Value::Dict(entries.collect())
    }

    #[test]
    fn a_binary_list_comes_back_as_it_was() {
        let long = "x".repeat(300);
        let list = dict(&[
            (
                "numbers",
                Value::Array(vec![Value::Int(-5), Value::Real(1.5), Value::Int(1 << 40)]),
            ),
            ("text", Value::Text("Grüße 👋".into())),
            ("long", Value::Text(long)),
            ("data", Value::Data(vec![0, 255, 7])),
            ("date", Value::Date(1_798_000_000)),
            (
                "flags",
                Value::Array(vec![Value::Bool(true), Value::Bool(false), Value::Null]),
            ),
            ("uid", Value::Uid(70_000)),
        ]);
        assert_eq!(read(&write(&list)).unwrap(), list);
    }

    #[test]
    fn an_xml_list_as_a_computer_writes_it() {
        let text = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>Device Name</key><string>A &amp; B</string>
	<key>Last Backup Date</key><date>2026-12-29T08:00:00Z</date>
	<key>Data</key><data>
	AP8H
	</data>
	<key>Is</key><true/><key>N</key><integer>-3</integer><key>List</key><array><real>0.5</real></array>
</dict></plist>"#;
        let list = read(text.as_bytes()).unwrap();
        assert_eq!(list.get("Device Name").unwrap().text(), Some("A & B"));
        assert_eq!(
            list.get("Last Backup Date"),
            Some(&Value::Date(1_798_531_200))
        );
        assert_eq!(list.get("Data").unwrap().data(), Some(&[0, 255, 7][..]));
        assert_eq!(list.get("N").unwrap().int(), Some(-3));
        assert_eq!(
            list.get("List"),
            Some(&Value::Array(vec![Value::Real(0.5)]))
        );
    }

    /// Any cut and any changed byte is an answer, never a panic or a long wait.
    #[test]
    fn a_damaged_list_is_an_error_or_another_list() {
        let list = dict(&[
            (
                "a",
                Value::Array(vec![Value::Int(1), Value::Data(vec![1; 40])]),
            ),
            ("b", dict(&[("c", Value::Text("d".into()))])),
        ]);
        let whole = write(&list);
        for i in 0..whole.len() {
            let _ = read(&whole[..i]);
            for with in [0, 0x0f, 0x7f, 0xa1, 0xaf, 0xd1, 0xdf, 0xff] {
                let mut other = whole.clone();
                other[i] = with;
                let _ = read(&other);
            }
        }
    }

    /// Lists that name themselves, and lists of lists that would fill the memory.
    #[test]
    fn a_list_that_never_ends_is_refused() {
        let of = |objects: &[Vec<u8>]| {
            let mut out = b"bplist00".to_vec();
            let mut offsets = Vec::new();
            for o in objects {
                offsets.push(out.len() as u8);
                out.extend(o);
            }
            let table = out.len() as u64;
            out.extend(offsets);
            out.extend([0, 0, 0, 0, 0, 0, 1, 1]);
            for n in [objects.len() as u64, 0, table] {
                out.extend(n.to_be_bytes());
            }
            out
        };
        assert!(read(&of(&[vec![0xa1, 0]])).is_err(), "it holds itself");
        let mut bomb: Vec<Vec<u8>> = (1..=12u8)
            .map(|next| [vec![0xaa], vec![next; 10]].concat())
            .collect();
        bomb.push(vec![0x08]);
        assert!(read(&of(&bomb)).is_err(), "10^12 values");
        let deep = format!("<plist>{}", "<array>".repeat(100_000));
        assert!(read(deep.as_bytes()).is_err());
    }
}
