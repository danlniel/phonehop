//! The phone's own tar, both ways. Backups read it with `copy`; restores write to it through
//! a `Sender`. What it does with an entry that does not fit differs between Android versions
//! (see `fake_phone/tar.rs`), so nothing else talks to it.

use std::io::Read;

use crate::Result;
use crate::format::safe_path::check_link_target;
use crate::format::tar_entry::EntryKind;
use crate::model::source::Source;

use names::escaped;

mod check;
mod copy;
mod names;
mod pattern;
mod send;

pub use check::{BrokenFile, SizeCheck, cannot_open, check_sizes, name_broken};
#[cfg(any(test, feature = "fake"))]
pub use check::{CAN_OPEN_SCRIPT, READ_SIZES_SCRIPT};
pub use copy::{
    AfterBreak, Copied, EntryError, copy, is_going_away, read_entries, sends_a_header_first, unread,
};
pub use names::{StoredNames, name_some, same_name_as};
pub use pattern::{MAX_PATTERN_BYTES, pattern_bytes, tar_pattern};
#[cfg(any(test, feature = "fake"))]
pub use send::{MAKE_FOLDER_SCRIPT, MAKE_LINK_SCRIPT, WRITE_ONE_SCRIPT};
pub use send::{Sender, Target};

/// The same as `entry_kind` for a link to `target`.
pub fn link_kind(
    rel: &str,
    target: &[u8],
    own_folders: &[String],
    warnings: &mut Vec<String>,
    source: Source,
) -> Option<EntryKind> {
    let shown = String::from_utf8_lossy(target).to_string();
    if check_link_target(rel, &shown, own_folders).is_err() {
        warnings.push(format!(
            "skipped link that may point outside its folder: {rel} -> {shown}"
        ));
        return None;
    }
    if std::str::from_utf8(target).is_err() {
        let lets = match source {
            Source::Backup => "a restore will let it point",
            Source::OldPhone => "the move lets it point",
        };
        warnings.push(format!(
            "{rel} points to {}, which is not valid text, so {lets} to {shown}",
            escaped(target)
        ));
    }
    Some(EntryKind::Symlink { target: shown })
}

/// What an entry from the phone is stored as. None, with a warning, for what no backup holds:
/// links out of their folder and the app's `own_folders`, and special files.
pub fn entry_kind<R: Read>(
    e: &tar::Entry<'_, R>,
    rel: &str,
    own_folders: &[String],
    warnings: &mut Vec<String>,
    source: Source,
) -> Result<Option<EntryKind>> {
    Ok(match e.header().entry_type() {
        tar::EntryType::Directory => Some(EntryKind::Dir),
        tar::EntryType::Regular | tar::EntryType::Continuous => {
            Some(EntryKind::File { size: e.size() })
        }
        tar::EntryType::Symlink => {
            let target = e.link_name_bytes().unwrap_or_default();
            link_kind(rel, &target, own_folders, warnings, source)
        }
        other => {
            warnings.push(format!("skipped special file {rel} ({other:?})"));
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_to_a_name_that_is_no_text_is_named() {
        let mut h = tar::Header::new_gnu();
        h.set_path("link").unwrap();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.as_old_mut().linkname[..3].copy_from_slice(b"b\xe4d");
        h.set_cksum();
        let mut b = tar::Builder::new(Vec::new());
        b.append(&h, std::io::empty()).unwrap();
        let archive = b.into_inner().unwrap();
        let mut archive = tar::Archive::new(archive.as_slice());
        let entry = archive.entries().unwrap().next().unwrap().unwrap();
        let mut warnings = Vec::new();
        let kind = entry_kind(&entry, "files/link", &[], &mut warnings, Source::Backup).unwrap();
        let target = "b\u{fffd}d".to_string();
        assert_eq!(kind, Some(EntryKind::Symlink { target }));
        assert_eq!(
            warnings,
            [
                "files/link points to b\\xe4d, which is not valid text, so a restore will let it point to b\u{fffd}d"
            ]
        );
        // While a move reads the old phone.
        let mut warnings = Vec::new();
        link_kind(
            "files/link",
            b"b\xe4d",
            &[],
            &mut warnings,
            Source::OldPhone,
        );
        assert_eq!(
            warnings,
            [
                "files/link points to b\\xe4d, which is not valid text, so the move lets it point to b\u{fffd}d"
            ]
        );
    }
}
