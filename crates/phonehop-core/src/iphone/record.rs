//! What `Manifest.db` says about one file: an archive of objects in a property list. Only its
//! date and its key matter. Its size does not: for a database that was in use it is wrong.

use crate::plist::{self, Value};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Record {
    /// Seconds since 1970; 0: unknown.
    pub modified: u64,
    /// The key of the file as the backup keeps it; None: not encrypted.
    pub key: Option<Vec<u8>>,
}

/// None: damaged.
pub fn read(archive: &[u8]) -> Option<Record> {
    let list = plist::read(archive).ok()?;
    let Value::Array(objects) = list.get("$objects")? else {
        return None;
    };
    let object = |v: &Value| match v {
        Value::Uid(n) => objects.get(*n).cloned(),
        other => Some(other.clone()),
    };
    let file = object(list.get("$top")?.get("root")?)?;
    let modified = file.get("LastModified").and_then(Value::int).unwrap_or(0);
    let key = match file.get("EncryptionKey") {
        None => None,
        Some(key) => match object(key)? {
            Value::Null => None,
            // The first object is this word: "nothing".
            Value::Text(word) if word == "$null" => None,
            Value::Data(key) => Some(key),
            key => Some(object(key.get("NS.data")?)?.data()?.to_vec()),
        },
    };
    let modified = modified.try_into().unwrap_or(0);
    Some(Record { modified, key })
}

/// For the backups that tests make.
#[cfg(any(test, feature = "fake"))]
pub fn write(record: &Record) -> Vec<u8> {
    let dict = |entries: Vec<(&str, Value)>| {
        let entries = entries.into_iter().map(|(k, v)| (k.to_string(), v));
        Value::Dict(entries.collect())
    };
    let mut file = vec![
        ("LastModified", Value::Int(record.modified as i64)),
        ("Size", Value::Int(1)),
        ("ProtectionClass", Value::Int(3)),
    ];
    let mut objects = vec![Value::Text("$null".into())];
    if let Some(key) = &record.key {
        file.push(("EncryptionKey", Value::Uid(2)));
        objects.push(dict(file));
        objects.push(dict(vec![("NS.data", Value::Data(key.clone()))]));
    } else {
        objects.push(dict(file));
    }
    plist::write(&dict(vec![
        ("$archiver", Value::Text("NSKeyedArchiver".into())),
        ("$top", dict(vec![("root", Value::Uid(1))])),
        ("$objects", Value::Array(objects)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_and_key_of_a_file() {
        for key in [None, Some(vec![3; 44])] {
            let record = Record {
                modified: 1_700_000_000,
                key,
            };
            assert_eq!(read(&write(&record)), Some(record));
        }
        assert_eq!(read(b"bplist00"), None);
    }

    /// An archive can say "nothing" in two ways: without the entry, or with the word `$null`.
    #[test]
    fn a_key_that_is_nothing_keeps_the_date() {
        let with = |key: Value| {
            let file = [
                ("LastModified".to_string(), Value::Int(5)),
                ("EncryptionKey".to_string(), key),
            ];
            let objects = vec![
                Value::Text("$null".into()),
                Value::Dict(file.into_iter().collect()),
            ];
            let top = [("root".to_string(), Value::Uid(1))];
            let list = [
                ("$top".to_string(), Value::Dict(top.into_iter().collect())),
                ("$objects".to_string(), Value::Array(objects)),
            ];
            read(&plist::write(&Value::Dict(list.into_iter().collect())))
        };
        let nothing = Record {
            modified: 5,
            key: None,
        };
        assert_eq!(with(Value::Uid(0)), Some(nothing));
        assert_eq!(with(Value::Uid(9)), None, "an object that is not there");
        assert_eq!(with(Value::Uid(1)), None, "an object that is no key");
    }
}
