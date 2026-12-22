//! On Android 9 and 10 the phone's tar stops at a link to a name of 100 bytes or more. Such
//! links are read one by one here and left out of the tar.

use std::io;

use crate::category::app_data::DataFolder;
use crate::category::phone_tar::{self, MAX_PATTERN_BYTES, pattern_bytes, tar_pattern};
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::EntryMeta;
use crate::{Error, Result};

/// Prints the date, the path and the target of each link, each with a NUL byte after it.
pub const READ_LINKS_SCRIPT: &str = "for l; do t=$(stat -c %Y \"$l\") && printf '%s\\0%s\\0' \"$t\" \"$l\" && readlink -n \"$l\" && printf '\\0' || exit 1; done";

struct LongLink {
    /// In the folder.
    path: String,
    mtime: u64,
    target: Vec<u8>,
}

/// The long links of one folder of an app.
#[derive(Default)]
pub struct LongLinks {
    links: Vec<LongLink>,
    /// tar `--exclude` patterns, one for each link.
    pub patterns: Vec<String>,
}

impl LongLinks {
    /// Asks the phone. A link that tar cannot leave out exactly is not in the answer: tar
    /// stops there, and says so.
    pub fn find(dev: &dyn Device, loc: DataFolder, folder: &str) -> Result<LongLinks> {
        let mut found = LongLinks::default();
        let holds_links = matches!(loc, DataFolder::Ce | DataFolder::De);
        if dev.info().sdk >= 30 || !holds_links {
            return Ok(found);
        }
        let find = Cmd::new("find")
            .args([folder, "-type", "l", "-size", "+99c"])
            .args(["-exec", "sh", "-c", READ_LINKS_SCRIPT, "sh", "{}", "+"])
            .root()
            .confirmed();
        let out = dev.run(&find)?;
        if out.code == 0 && !out.is_confirmed() {
            return Err(Error::DeviceGone(dev.info().serial.clone()));
        }
        let mut room = MAX_PATTERN_BYTES;
        let fields: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
        // After the last NUL comes the confirmation, or a link that was not read to its end.
        for link in fields[..fields.len() - 1].chunks_exact(3) {
            let path = String::from_utf8_lossy(link[1]);
            let below = path.strip_prefix(folder).unwrap_or_default();
            let Ok(path) = safe_rel_path(below.trim_start_matches('/')) else {
                continue;
            };
            if loc.never_touches(path.split('/').next().unwrap_or_default()) {
                continue;
            }
            let Some(pattern) = tar_pattern(&path).filter(|p| pattern_bytes(p) <= room) else {
                continue;
            };
            room -= pattern_bytes(&pattern);
            found.patterns.push(pattern);
            found.links.push(LongLink {
                path,
                mtime: String::from_utf8_lossy(link[0]).parse().unwrap_or(0),
                target: link[2].to_vec(),
            });
        }
        Ok(found)
    }

    /// Writes them into the backup, after the same checks as links from tar.
    pub fn store(
        &self,
        writer: &mut PartSeriesWriter,
        loc: DataFolder,
        own_folders: &[String],
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        for link in &self.links {
            let kind = phone_tar::link_kind(&link.path, &link.target, own_folders, warnings);
            let Some(kind) = kind else {
                continue;
            };
            let entry = EntryMeta {
                path: format!("{}/{}", loc.prefix(), link.path),
                mtime: link.mtime,
                mode: 0o777,
                kind,
            };
            writer.append(&entry, &mut io::empty())?;
        }
        Ok(())
    }
}
