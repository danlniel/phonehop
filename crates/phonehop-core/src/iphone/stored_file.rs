//! One file of an iPhone backup: as it is, or decrypted while it is read. Nothing decrypted
//! goes to the disk.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use aws_lc_rs::cipher::{AES_256, DecryptingKey, DecryptionContext, UnboundCipherKey};
use aws_lc_rs::iv::FixedLength;

use crate::iphone::keys::FileKey;
use crate::{Error, Result};

const BLOCK: usize = 16;
const PIECE: usize = 64 * 1024;

pub struct StoredFile {
    file: File,
    /// None: the file is not encrypted.
    key: Option<DecryptingKey>,
    /// The last encrypted block: the next one needs it.
    before: [u8; BLOCK],
    piece: Vec<u8>,
    at: usize,
    left: u64,
    len: u64,
}

fn cannot_decrypt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "it cannot be decrypted")
}

fn decrypt(key: &DecryptingKey, before: &mut [u8; BLOCK], piece: &mut [u8]) -> io::Result<()> {
    let Some(last) = piece.last_chunk::<BLOCK>().copied() else {
        return Ok(());
    };
    let start = DecryptionContext::Iv128(FixedLength::from(*before));
    key.decrypt(piece, start).map_err(|_| cannot_decrypt())?;
    *before = last;
    Ok(())
}

impl StoredFile {
    /// A backup may come from anyone: a link in it could lead to any file of this computer.
    pub fn open(path: &Path, key: Option<&FileKey>) -> Result<StoredFile> {
        let gone = || Error::Format("a file of the iPhone backup is missing".into());
        let is_file = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
        let is_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        if !is_file(path) || !path.parent().is_some_and(is_dir) {
            return Err(gone());
        }
        let mut file = File::open(path)?;
        let stored = file.metadata()?.len();
        let mut f = StoredFile {
            key: None,
            before: [0; BLOCK],
            piece: Vec::new(),
            at: 0,
            left: stored,
            len: stored,
            file: file.try_clone()?,
        };
        let Some(key) = key.filter(|_| stored > 0) else {
            return Ok(f);
        };
        let damaged = || Error::Format("a file of the iPhone backup is damaged".into());
        let key = UnboundCipherKey::new(&AES_256, &key.0).and_then(DecryptingKey::cbc);
        let key = key.map_err(|_| damaged())?;
        if stored % BLOCK as u64 != 0 {
            return Err(damaged());
        }
        // The end of the last block says how long the file is: a tar needs that first.
        let mut end = [0u8; 2 * BLOCK];
        let from = stored.saturating_sub(end.len() as u64);
        file.seek(SeekFrom::Start(from))?;
        let end = &mut end[2 * BLOCK - (stored - from) as usize..];
        file.read_exact(end)?;
        let mut before = [0; BLOCK];
        decrypt(&key, &mut before, end)?;
        let fill = usize::from(end[end.len() - 1]);
        let filled = (1..=BLOCK).contains(&fill);
        if !filled
            || end[end.len() - fill..]
                .iter()
                .any(|b| usize::from(*b) != fill)
        {
            return Err(damaged());
        }
        file.seek(SeekFrom::Start(0))?;
        f.len = stored - fill as u64;
        f.left = f.len;
        f.key = Some(key);
        Ok(f)
    }

    /// How many bytes it gives.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Read for StoredFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        if self.at == self.piece.len() {
            // In whole blocks, with the filling of the last one.
            let blocks = self.left.div_ceil(BLOCK as u64) * BLOCK as u64;
            self.piece.resize(blocks.min(PIECE as u64) as usize, 0);
            self.at = 0;
            let wanted = match self.key {
                Some(_) => self.piece.len(),
                None => self.left.min(PIECE as u64) as usize,
            };
            self.piece.truncate(wanted);
            self.file.read_exact(&mut self.piece)?;
            if let Some(key) = &self.key {
                decrypt(key, &mut self.before, &mut self.piece)?;
            }
        }
        let have = (self.piece.len() - self.at).min(buf.len());
        let n = usize::try_from(self.left).map_or(have, |left| have.min(left));
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        self.left -= n as u64;
        Ok(n)
    }
}

/// Encrypts a file as an iPhone does, for the backups that tests make.
#[cfg(any(test, feature = "fake"))]
pub fn encrypt(content: &[u8], key: &FileKey) -> Vec<u8> {
    use aws_lc_rs::cipher::{EncryptingKey, EncryptionContext};
    let fill = BLOCK - content.len() % BLOCK;
    let mut out = [content, &vec![fill as u8; fill]].concat();
    let key = EncryptingKey::cbc(UnboundCipherKey::new(&AES_256, &key.0).unwrap()).unwrap();
    let start = EncryptionContext::Iv128(FixedLength::from([0; BLOCK]));
    key.less_safe_encrypt(&mut out, start).unwrap();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iphone::keys::lock;

    fn read(path: &Path, key: Option<&FileKey>) -> Result<Vec<u8>> {
        let mut f = StoredFile::open(path, key)?;
        let (len, mut out) = (f.len(), Vec::new());
        f.read_to_end(&mut out)?;
        assert_eq!(out.len() as u64, len);
        Ok(out)
    }

    #[test]
    fn a_file_of_any_length_comes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f");
        let (key, _) = lock::file(1);
        for len in [
            0,
            1,
            15,
            16,
            17,
            31,
            32,
            PIECE - 1,
            PIECE,
            PIECE + 1,
            3 * PIECE + 5,
        ] {
            let content: Vec<u8> = (0..len).map(|i| (i * 7 / 3) as u8).collect();
            std::fs::write(&path, &content).unwrap();
            assert_eq!(read(&path, None).unwrap(), content, "{len}");
            std::fs::write(&path, encrypt(&content, &key)).unwrap();
            assert_eq!(read(&path, Some(&key)).unwrap(), content, "{len}");
        }
        std::fs::write(&path, b"").unwrap();
        assert_eq!(read(&path, Some(&key)).unwrap(), b"");
    }

    #[test]
    fn a_damaged_file_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f");
        let (key, _) = lock::file(1);
        // Cut after a whole block, a file can look complete: one in 256 does.
        let whole = encrypt(&[200; 100], &key);
        std::fs::write(&path, &whole[..90]).unwrap();
        assert!(StoredFile::open(&path, Some(&key)).is_err(), "half a block");
        std::fs::write(&path, &whole[..96]).unwrap();
        assert!(StoredFile::open(&path, Some(&key)).is_err(), "no end");
        assert!(StoredFile::open(&path, Some(&lock::file(2).0)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_no_file_of_the_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let (secret, folder) = (tmp.path().join("secret"), tmp.path().join("ab"));
        std::fs::write(&secret, b"s").unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&secret, folder.join("f")).unwrap();
        assert!(StoredFile::open(&folder.join("f"), None).is_err());
        std::fs::write(folder.join("g"), b"g").unwrap();
        std::os::unix::fs::symlink(&folder, tmp.path().join("cd")).unwrap();
        assert!(StoredFile::open(&tmp.path().join("cd/g"), None).is_err());
        assert!(StoredFile::open(&folder.join("g"), None).is_ok());
    }
}
