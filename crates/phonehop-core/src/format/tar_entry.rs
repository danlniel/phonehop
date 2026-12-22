//! One entry of a part: a file, a folder or a link, with its path, date and mode.

use std::io::{self, Read, Write};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File { size: u64 },
    Symlink { target: String },
}

impl EntryKind {
    /// The size of a file; None for a folder or a link.
    pub fn file_size(&self) -> Option<u64> {
        match self {
            EntryKind::File { size } => Some(*size),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryMeta {
    pub path: String,
    pub mtime: u64,
    pub mode: u32,
    pub kind: EntryKind,
}

/// Append one entry with a fresh header: keeps path, mtime, mode and type; drops uid/gid.
/// Returns the file size (0 for directories and links). Shared by backup and restore.
pub fn append_entry<W: Write>(
    b: &mut tar::Builder<W>,
    entry: &EntryMeta,
    data: &mut dyn Read,
) -> io::Result<u64> {
    let mut h = tar::Header::new_gnu();
    h.set_mtime(entry.mtime);
    h.set_mode(entry.mode);
    h.set_uid(0);
    h.set_gid(0);
    match &entry.kind {
        EntryKind::Dir => {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_size(0);
            b.append_data(&mut h, &entry.path, io::empty())?;
            Ok(0)
        }
        EntryKind::File { size } => {
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(*size);
            b.append_data(&mut h, &entry.path, data)?;
            Ok(*size)
        }
        EntryKind::Symlink { target } => {
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, &entry.path, target)?;
            Ok(0)
        }
    }
}
