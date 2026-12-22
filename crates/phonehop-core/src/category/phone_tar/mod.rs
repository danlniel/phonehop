//! The phone's own tar, both ways. Backups read it with `copy`; restores write to it through
//! a `Sender`. What it does with an entry that does not fit differs between Android versions
//! (see `fake_phone/tar.rs`), so nothing else talks to it.

use std::io::Read;

use crate::Result;
use crate::format::safe_path::check_link_target;
use crate::format::tar_entry::EntryKind;

mod check;
mod copy;
mod send;

pub use check::{BrokenFile, READ_SIZES_SCRIPT, SizeCheck, check_sizes, name_broken};
pub use copy::{Copied, copy};
pub use send::{MAKE_FOLDER_SCRIPT, MAKE_LINK_SCRIPT, Sender, Target, WRITE_ONE_SCRIPT};

/// What an entry from the phone is stored as. None, with a warning, for what no backup holds:
/// links out of their folder and the app's `own_folders`, and special files.
pub fn entry_kind<R: Read>(
    e: &tar::Entry<'_, R>,
    rel: &str,
    own_folders: &[String],
    warnings: &mut Vec<String>,
) -> Result<Option<EntryKind>> {
    Ok(match e.header().entry_type() {
        tar::EntryType::Directory => Some(EntryKind::Dir),
        tar::EntryType::Regular | tar::EntryType::Continuous => {
            Some(EntryKind::File { size: e.size() })
        }
        tar::EntryType::Symlink => {
            let target = e
                .link_name()?
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if check_link_target(rel, &target, own_folders).is_err() {
                warnings.push(format!(
                    "skipped link that may point outside its folder: {rel} -> {target}"
                ));
                None
            } else {
                Some(EntryKind::Symlink { target })
            }
        }
        other => {
            warnings.push(format!("skipped special file {rel} ({other:?})"));
            None
        }
    })
}
