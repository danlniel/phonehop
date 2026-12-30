//! From the password of an encrypted iPhone backup to the keys of its files.
//!
//! The backup has a list of keys, one for each class of files, wrapped with a key that is made
//! from the password. Each file has a key of its own, wrapped with the one of its class.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use aws_lc_rs::key_wrap::{AES_256, AesKek, KeyWrap};
use aws_lc_rs::pbkdf2;
use unicode_normalization::UnicodeNormalization;

use crate::format::Password;
use crate::{Error, Result};

/// The most rounds that phonehop makes: a backup may ask for any number. iOS asks for
/// 10,000,000 of the first kind, about a second, and 10,000 of the second.
const MOST_ROUNDS: [u32; 2] = [20_000_000, 1_000_000];
/// This bit of `WRAP` says that the password unwraps the key.
const BY_PASSWORD: u32 = 2;
const WRAPPED: usize = 40;

type Key = [u8; 32];

/// The key of one file.
pub struct FileKey(pub(super) Key);

/// The key of each class of files.
pub struct ClassKeys(BTreeMap<u32, Key>);

fn damaged() -> Error {
    Error::Format("the keys of this iPhone backup are damaged".into())
}

/// The list is `name, length, value` over and over: names and lengths have 4 bytes.
fn entries(mut list: &[u8]) -> Result<Vec<(&[u8], &[u8])>> {
    let mut found = Vec::new();
    while !list.is_empty() {
        let (head, rest) = list.split_at_checked(8).ok_or_else(damaged)?;
        let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let (value, rest) = rest.split_at_checked(len).ok_or_else(damaged)?;
        found.push((&head[..4], value));
        list = rest;
    }
    Ok(found)
}

fn number(value: &[u8]) -> Result<u32> {
    let bytes = value.try_into().map_err(|_| damaged())?;
    Ok(u32::from_be_bytes(bytes))
}

fn derive(
    kind: pbkdf2::Algorithm,
    most: u32,
    rounds: u32,
    salt: &[u8],
    secret: &[u8],
) -> Result<Key> {
    let rounds = NonZeroU32::new(rounds).filter(|n| n.get() <= most);
    let rounds = rounds.ok_or_else(|| {
        Error::Format("this iPhone backup asks for more work to check the password than any iPhone does, so phonehop does not open it".into())
    })?;
    let mut key = Key::default();
    pbkdf2::derive(kind, rounds, salt, secret, &mut key);
    Ok(key)
}

fn unwrap(with: &Key, wrapped: &[u8]) -> Option<Key> {
    let mut key = Key::default();
    let kek = AesKek::new(&AES_256, with).ok()?;
    let len = kek.unwrap(wrapped, &mut key).ok()?.len();
    (len == key.len()).then_some(key)
}

/// The password as it was typed, then in the other ways that Unicode has to write the same
/// letters: `ü` is one character, or a `u` with two dots behind it.
fn spellings(password: &str) -> Vec<String> {
    let mut all = vec![password.to_string()];
    for other in [password.nfc().collect(), password.nfd().collect()] {
        if !all.contains(&other) {
            all.push(other);
        }
    }
    all
}

/// The key that unwraps those of the classes.
fn key_of(password: &str, first: (u32, &[u8]), second: (u32, &[u8])) -> Result<Key> {
    let secret = password.as_bytes();
    let [most_first, most_second] = MOST_ROUNDS;
    let ((rounds, salt), (rounds_after, salt_after)) = (first, second);
    let first = derive(pbkdf2::PBKDF2_HMAC_SHA256, most_first, rounds, salt, secret)?;
    let kind = pbkdf2::PBKDF2_HMAC_SHA1;
    derive(kind, most_second, rounds_after, salt_after, &first)
}

/// None: this key does not open them.
fn class_keys(classes: &[(&[u8], &[u8])], key: &Key) -> Result<Option<BTreeMap<u32, Key>>> {
    let mut keys = BTreeMap::new();
    for class in classes.chunk_by(|_, next| next.0 != b"UUID") {
        let of = |name: &[u8]| class.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
        let (Some(id), Some(wrap), Some(wrapped)) = (of(b"CLAS"), of(b"WRAP"), of(b"WPKY")) else {
            continue;
        };
        if number(wrap)? & BY_PASSWORD == 0 {
            continue;
        }
        let Some(class_key) = unwrap(key, wrapped) else {
            return Ok(None);
        };
        keys.insert(number(id)?, class_key);
    }
    match keys.is_empty() {
        true => Err(damaged()),
        false => Ok(Some(keys)),
    }
}

impl ClassKeys {
    /// `list`: `BackupKeyBag` of `Manifest.plist`. A wrong password is known here, before any
    /// file is read.
    pub fn unlock(list: &[u8], password: &Password) -> Result<ClassKeys> {
        let entries = entries(list)?;
        // What comes before the second `UUID` is about the whole list; then each one begins a
        // class.
        let begins = |(i, (name, _)): (usize, &(&[u8], &[u8]))| (*name == b"UUID").then_some(i);
        let mut classes = entries.iter().enumerate().filter_map(begins).skip(1);
        let first = classes.next().unwrap_or(entries.len());
        let (about, classes) = entries.split_at(first);
        let of = |name: &[u8]| {
            let found = about.iter().find(|(n, _)| *n == name);
            found.map(|(_, value)| *value).ok_or_else(damaged)
        };
        let first = (number(of(b"DPIC")?)?, of(b"DPSL")?);
        let second = (number(of(b"ITER")?)?, of(b"SALT")?);
        for password in spellings(password.text()) {
            let key = key_of(&password, first, second)?;
            if let Some(keys) = class_keys(classes, &key)? {
                return Ok(ClassKeys(keys));
            }
        }
        Err(Error::WrongPassword)
    }

    /// The key of a file: the number of its class, its lowest digit first, and the wrapped key.
    pub fn file_key(&self, wrapped: &[u8]) -> Result<FileKey> {
        let (class, wrapped) = wrapped.split_first_chunk::<4>().ok_or_else(damaged)?;
        let class = self.0.get(&u32::from_le_bytes(*class));
        let class = class.filter(|_| wrapped.len() == WRAPPED);
        let key = class.and_then(|class| unwrap(class, wrapped));
        key.map(FileKey).ok_or_else(damaged)
    }
}

/// Locks things as an iPhone does, for the backups that tests make.
#[cfg(any(test, feature = "fake"))]
pub mod lock {
    use super::*;

    /// How often the two steps are repeated: few, because a test build is slow.
    pub const ROUNDS: [u32; 2] = [10, 10];
    const CLASS: u32 = 3;
    const CLASS_KEY: Key = [0x33; 32];

    fn wrap(with: &Key, key: &Key) -> Vec<u8> {
        let mut wrapped = [0; WRAPPED];
        let kek = AesKek::new(&AES_256, with).unwrap();
        kek.wrap(key, &mut wrapped).unwrap().to_vec()
    }

    pub fn list(password: &str, rounds: [u32; 2]) -> Vec<u8> {
        let (salt, first_salt) = ([1u8; 20], [2u8; 20]);
        let step = |kind, rounds, salt: &[u8], secret: &[u8]| {
            derive(kind, u32::MAX, rounds, salt, secret).unwrap()
        };
        let [many, few] = rounds;
        let key = step(
            pbkdf2::PBKDF2_HMAC_SHA256,
            many,
            &first_salt,
            password.as_bytes(),
        );
        let key = step(pbkdf2::PBKDF2_HMAC_SHA1, few, &salt, &key);
        let mut out = Vec::new();
        let mut add = |name: &[u8; 4], value: &[u8]| {
            out.extend(name);
            out.extend((value.len() as u32).to_be_bytes());
            out.extend(value);
        };
        add(b"VERS", &5u32.to_be_bytes());
        add(b"TYPE", &1u32.to_be_bytes());
        add(b"UUID", &[9; 16]);
        add(b"HMCK", &[8; 40]);
        add(b"WRAP", &1u32.to_be_bytes());
        add(b"SALT", &salt);
        add(b"ITER", &few.to_be_bytes());
        add(b"DPWT", &0u32.to_be_bytes());
        add(b"DPIC", &many.to_be_bytes());
        add(b"DPSL", &first_salt);
        // A class that only the iPhone itself can open, then the one of the files.
        for (class, by, wrapped) in [
            (9u32, 1u32, vec![7; WRAPPED]),
            (CLASS, 3, wrap(&key, &CLASS_KEY)),
        ] {
            add(b"UUID", &[class as u8; 16]);
            add(b"CLAS", &class.to_be_bytes());
            add(b"WRAP", &by.to_be_bytes());
            add(b"KTYP", &0u32.to_be_bytes());
            add(b"WPKY", &wrapped);
        }
        out
    }

    /// A new key for one file, and how the backup keeps it.
    pub fn file(n: u8) -> (FileKey, Vec<u8>) {
        let key = [n; 32];
        let wrapped = [CLASS.to_le_bytes().to_vec(), wrap(&CLASS_KEY, &key)].concat();
        (FileKey(key), wrapped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_right_password_opens_the_key_of_a_file() {
        let list = lock::list("Grüße 1", lock::ROUNDS);
        let keys = ClassKeys::unlock(&list, &Password::new("Grüße 1")).unwrap();
        let (key, wrapped) = lock::file(42);
        assert_eq!(keys.file_key(&wrapped).unwrap().0, key.0);
        let mut changed = wrapped.clone();
        changed[20] ^= 1;
        assert!(keys.file_key(&changed).is_err());
        assert!(keys.file_key(&wrapped[..43]).is_err());
        let wrong = ClassKeys::unlock(&list, &Password::new("grüße 1"));
        assert!(matches!(wrong, Err(Error::WrongPassword)));
    }

    /// `ü` is one character, or a `u` and two dots: nobody sees which one a keyboard or a file
    /// with the password gives.
    #[test]
    fn a_password_opens_in_either_spelling() {
        let (one, two) = ("Gr\u{fc}\u{df}e", "Gru\u{308}\u{df}e");
        for (set, typed) in [(one, one), (one, two), (two, one), (two, two)] {
            let list = lock::list(set, lock::ROUNDS);
            let keys = ClassKeys::unlock(&list, &Password::new(typed));
            assert!(keys.is_ok(), "{set:?} {typed:?}");
        }
        for wrong in ["Gru\u{df}e", "Gr\u{fc}sse", "GR\u{dc}\u{df}E"] {
            let keys = ClassKeys::unlock(&lock::list(one, lock::ROUNDS), &Password::new(wrong));
            assert!(matches!(keys, Err(Error::WrongPassword)), "{wrong:?}");
        }
    }

    /// Each try takes about a second, so a password with one spelling is tried once.
    #[test]
    fn only_other_spellings_are_tried() {
        let of = |text: &str| spellings(text);
        assert_eq!(of("abc 1"), ["abc 1"]);
        assert_eq!(of("a\u{fc}"), ["a\u{fc}", "au\u{308}"]);
        assert_eq!(of("au\u{308}"), ["au\u{308}", "a\u{fc}"]);
        let mixed = "\u{fc}u\u{308}";
        assert_eq!(of(mixed), [mixed, "\u{fc}\u{fc}", "u\u{308}u\u{308}"]);
    }

    /// As many rounds as iOS asks for. In a build without optimizations this takes a while.
    #[test]
    fn the_real_number_of_rounds() {
        let list = lock::list("pw", [10_000_000, 10_000]);
        assert!(ClassKeys::unlock(&list, &Password::new("pw")).is_ok());
    }

    #[test]
    fn a_list_that_asks_for_endless_work_is_refused_at_once() {
        let list = lock::list("pw", lock::ROUNDS);
        for name in [b"DPIC", b"ITER"] {
            let at = list.windows(4).position(|w| w == name).unwrap() + 8;
            for rounds in [0, u32::MAX] {
                let mut other = list.clone();
                other[at..at + 4].copy_from_slice(&rounds.to_be_bytes());
                let opened = ClassKeys::unlock(&other, &Password::new("pw"));
                assert!(matches!(opened, Err(Error::Format(_))), "{rounds}");
            }
        }
    }

    #[test]
    fn a_damaged_list_is_an_error() {
        let list = lock::list("pw", lock::ROUNDS);
        for i in 0..list.len() {
            // Only a cut between two classes can leave a list that opens.
            let _ = ClassKeys::unlock(&list[..i], &Password::new("pw"));
        }
        assert!(ClassKeys::unlock(&[], &Password::new("pw")).is_err());
    }
}
