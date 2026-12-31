use std::io::{Read, Write};

use age::secrecy::SecretString;
use unicode_normalization::UnicodeNormalization;

use crate::{Error, Result};

/// Highest scrypt work factor accepted when decrypting (2^22, about 4 GiB of memory). age's
/// own cap depends on how fast this computer is, so a backup made on a much faster one would
/// not open.
pub const MAX_WORK_FACTOR: u8 = 22;

#[derive(Clone)]
pub struct Password(String);

impl Password {
    pub fn new(s: impl Into<String>) -> Self {
        Password(s.into())
    }
    /// This text, then the other ways that Unicode has to write the same letters: `ü` is one
    /// character, or a `u` with two dots behind it. Nobody sees which one a keyboard or a file
    /// gives, but the keys made from them differ.
    pub fn spellings(text: &str) -> Vec<String> {
        let mut all = vec![text.to_string()];
        for other in [text.nfc().collect(), text.nfd().collect()] {
            if !all.contains(&other) {
                all.push(other);
            }
        }
        all
    }
    /// For the keys of an iPhone backup, which are made from it.
    pub(crate) fn text(&self) -> &str {
        &self.0
    }
    fn secret(&self) -> SecretString {
        SecretString::from(self.0.clone())
    }
}

/// Debug output for a secret value: `***`.
pub(crate) struct Hidden;

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(***)")
    }
}

pub fn encrypt_writer<W: Write>(
    w: W,
    pw: &Password,
    work_factor: Option<u8>,
) -> Result<age::stream::StreamWriter<W>> {
    let encryptor = match work_factor {
        None => age::Encryptor::with_user_passphrase(pw.secret()),
        Some(n) => {
            let mut r = age::scrypt::Recipient::new(pw.secret());
            r.set_work_factor(n);
            age::Encryptor::with_recipients(std::iter::once(&r as &dyn age::Recipient))
                .map_err(|e| Error::Format(e.to_string()))?
        }
    };
    Ok(encryptor.wrap_output(w)?)
}

pub fn decrypt_reader<R: Read>(r: R, pw: &Password) -> Result<age::stream::StreamReader<R>> {
    let d = age::Decryptor::new(r).map_err(map_decrypt)?;
    let mut id = age::scrypt::Identity::new(pw.secret());
    id.set_max_work_factor(MAX_WORK_FACTOR);
    d.decrypt(std::iter::once(&id as &dyn age::Identity))
        .map_err(map_decrypt)
}

fn map_decrypt(e: age::DecryptError) -> Error {
    match e {
        age::DecryptError::NoMatchingKeys
        | age::DecryptError::DecryptionFailed
        | age::DecryptError::KeyDecryptionFailed => Error::WrongPassword,
        age::DecryptError::Io(io) => Error::Io(io),
        other => Error::Format(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn round_trip(work_factor: u8) {
        let pw = Password::new("pw");
        let mut w = encrypt_writer(Vec::new(), &pw, Some(work_factor)).unwrap();
        w.write_all(b"secret").unwrap();
        let bytes = w.finish().unwrap();
        let mut out = Vec::new();
        decrypt_reader(bytes.as_slice(), &pw)
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, b"secret");
    }

    #[test]
    fn low_work_factors_still_open() {
        round_trip(10);
        assert_eq!(MAX_WORK_FACTOR, 22);
    }

    /// A hand-made header that asks for more than MAX_WORK_FACTOR is refused before any
    /// scrypt work (2^23 would need about 8 GiB of memory).
    #[test]
    fn work_factors_above_the_cap_are_refused_at_once() {
        let pw = Password::new("pw");
        let mut w = encrypt_writer(Vec::new(), &pw, Some(10)).unwrap();
        w.write_all(b"secret").unwrap();
        let mut bytes = w.finish().unwrap();
        let line = bytes.iter().position(|b| *b == b'\n').unwrap() + 1;
        let end = line + bytes[line..].iter().position(|b| *b == b'\n').unwrap();
        let stanza = String::from_utf8(bytes[line..end].to_vec()).unwrap();
        assert!(
            stanza.starts_with("-> scrypt ") && stanza.ends_with(" 10"),
            "{stanza}"
        );
        bytes.splice(end - 2..end, *b"23");
        let started = std::time::Instant::now();
        let err = decrypt_reader(bytes.as_slice(), &pw)
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(err, Error::Format(_)), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// A backup from a much faster computer. Needs about 4 GiB of memory:
    /// `cargo test -p phonehop-core --release -- --ignored work_factor_22`
    #[test]
    #[ignore = "needs about 4 GiB of memory; run by hand once"]
    fn work_factor_22_opens() {
        round_trip(MAX_WORK_FACTOR);
    }
}
