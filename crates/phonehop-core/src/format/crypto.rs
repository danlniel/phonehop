use std::io::{Read, Write};

use age::secrecy::SecretString;

use crate::{Error, Result};

#[derive(Clone)]
pub struct Password(String);

impl Password {
    pub fn new(s: impl Into<String>) -> Self {
        Password(s.into())
    }
    fn secret(&self) -> SecretString {
        SecretString::from(self.0.clone())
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
    let id = age::scrypt::Identity::new(pw.secret());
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
