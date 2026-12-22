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

/// Do the names of this entry fit into one header of the `ustar` kind? The path may take 100
/// bytes, or be split at a slash into 155 and 100; Android 9 and 10 take 255 in all.
pub fn fits_in_ustar(entry: &EntryMeta) -> bool {
    let path = entry.path.as_bytes();
    let splits = |i: usize| path[i] == b'/' && path.len() - i - 1 <= 100;
    let path_fits = path.len() <= 100 || path.len() <= 255 && (1..path.len().min(156)).any(splits);
    match &entry.kind {
        EntryKind::Symlink { target } => path_fits && target.len() <= 100,
        _ => path_fits,
    }
}

/// Append one entry with a fresh header: keeps path, mtime, mode and type; drops uid/gid.
/// Returns the file size (0 for directories and links). Shared by backup and restore.
pub fn append_entry<W: Write>(
    b: &mut tar::Builder<W>,
    entry: &EntryMeta,
    data: &mut dyn Read,
) -> io::Result<u64> {
    append_with(tar::Header::new_gnu(), b, entry, data)
}

/// The same for an entry that `fits_in_ustar`: no name gets a record of its own.
pub fn append_ustar_entry<W: Write>(
    b: &mut tar::Builder<W>,
    entry: &EntryMeta,
    data: &mut dyn Read,
) -> io::Result<u64> {
    append_with(tar::Header::new_ustar(), b, entry, data)
}

fn append_with<W: Write>(
    mut h: tar::Header,
    b: &mut tar::Builder<W>,
    entry: &EntryMeta,
    data: &mut dyn Read,
) -> io::Result<u64> {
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
