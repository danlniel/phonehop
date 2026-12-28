//! Reads the parts of a series: checksum, decryption, unpacking.

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;

use crate::checksum::sha256_file;
use crate::format::crypto::decrypt_reader;
use crate::format::safe_path::part_file;
use crate::format::{PartInfo, Password};
use crate::model::source::Source;
use crate::{Error, Result};

/// Largest JSON entry that is read (a hand-made backup may claim anything).
pub const MAX_JSON_ENTRY: u64 = 16 * 1024 * 1024;

/// The parts of one series in a backup folder.
#[derive(Clone, Copy)]
pub struct SeriesReader<'a> {
    root: &'a Path,
    parts: &'a [PartInfo],
    password: Option<&'a Password>,
    source: Source,
}

impl<'a> SeriesReader<'a> {
    pub fn new(root: &'a Path, parts: &'a [PartInfo], password: Option<&'a Password>) -> Self {
        SeriesReader {
            root,
            parts,
            password,
            source: Source::Backup,
        }
    }

    /// Parts that were just read from `source`, as in a move.
    pub fn read_from(self, source: Source) -> Self {
        SeriesReader { source, ..self }
    }

    /// Where the parts come from, for the texts about them.
    pub fn source(&self) -> Source {
        self.source
    }

    pub fn parts(&self) -> &'a [PartInfo] {
        self.parts
    }

    /// Checks every part against the checksum in the manifest.
    pub fn verify(&self) -> Result<()> {
        for part in self.parts {
            verify_checksum(self.root, part)?;
        }
        Ok(())
    }

    /// Whether this part is as it was written; its checksum says so. False also when it is gone.
    pub fn is_sound(&self, part: &PartInfo) -> Result<bool> {
        match verify_checksum(self.root, part) {
            Err(Error::Checksum(_)) => Ok(false),
            checked => checked.map(|()| true),
        }
    }

    /// Decrypts and unpacks one of the parts.
    pub fn open(&self, part: &PartInfo) -> Result<tar::Archive<Box<dyn Read>>> {
        open_part(self.root, part, self.password)
    }

    /// Reads the JSON entry `name` (checksums first; at most 16 MiB).
    pub fn read_json_entry<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<T> {
        self.verify()?;
        for part in self.parts {
            let mut ar = self.open(part)?;
            for entry in ar.entries()? {
                let mut e = entry?;
                if e.path()?.to_string_lossy() != name {
                    continue;
                }
                if e.size() > MAX_JSON_ENTRY {
                    return Err(Error::Format(format!("{name} is too big")));
                }
                let mut buf = Vec::new();
                e.read_to_end(&mut buf)?;
                return Ok(serde_json::from_slice(&buf)?);
            }
        }
        Err(Error::Format(format!("the backup part has no {name}")))
    }
}

pub fn verify_checksum(root: &Path, part: &PartInfo) -> Result<()> {
    let path = part_file(root, &part.path)?;
    let ok = path.is_file()
        && fs::metadata(&path)?.len() == part.bytes
        && sha256_file(&path)? == part.sha256;
    if ok {
        Ok(())
    } else {
        Err(Error::Checksum(part.path.clone()))
    }
}

pub fn open_part(
    root: &Path,
    part: &PartInfo,
    password: Option<&Password>,
) -> Result<tar::Archive<Box<dyn Read>>> {
    let f = BufReader::new(File::open(part_file(root, &part.path)?)?);
    let plain: Box<dyn Read> = if part.path.ends_with(".age") {
        let pw = password
            .ok_or_else(|| Error::Usage("this backup is encrypted; a password is needed".into()))?;
        Box::new(decrypt_reader(f, pw)?)
    } else {
        Box::new(f)
    };
    let z: Box<dyn Read> = Box::new(super::tar_guard::TarGuard::new(
        zstd::stream::read::Decoder::new(plain)?,
    ));
    Ok(tar::Archive::new(z))
}
