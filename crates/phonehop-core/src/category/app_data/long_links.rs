//! On Android 9 and 10 the phone's tar stops at a link to a name of 100 bytes or more. Such
//! links are read one by one here and left out of the tar.

use std::io;

use crate::category::app_data::DataFolder;
use crate::category::phone_tar::{self, MAX_PATTERN_BYTES, pattern_bytes, tar_pattern};
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::error::one_line;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::EntryMeta;
use crate::{Error, Result};

/// Prints the date, the path and the target of each link, and an empty field that ends the
/// record, each with a NUL byte after it.
pub const READ_LINKS_SCRIPT: &str = "for l; do t=$(stat -c %Y \"$l\") && printf '%s\\0%s\\0' \"$t\" \"$l\" && readlink -n \"$l\" && printf '\\0\\0' || exit 1; done";

/// `find -size` for a target of more than 95 bytes. Hex, because without a unit a digit at the
/// end means blocks of 512 bytes, and Android 9 fails at every unit. So 99 cannot be written.
const LONG: &str = "+0x5f";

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
    /// Why none could be read. This matters only when tar stops at one.
    pub unread: Option<String>,
}

/// The date, path and target of each link in the answer of `READ_LINKS_SCRIPT`. None when one
/// record is not whole: the next one would be read as its end.
fn records(answer: &[u8]) -> Option<Vec<[&[u8]; 3]>> {
    let mut fields: Vec<&[u8]> = answer.split(|b| *b == 0).collect();
    fields.pop(); // after the last NUL comes the confirmation
    let records = fields.chunks(4).map(|record| match record {
        [date, path, target, []] => Some([*date, *path, *target]),
        _ => None,
    });
    records.collect()
}

impl LongLinks {
    /// Asks the phone. A link that tar cannot leave out exactly is not in the answer: tar
    /// stops there, and says so.
    pub fn find(dev: &dyn Device, loc: DataFolder, folder: &str) -> Result<LongLinks> {
        let mut found = LongLinks::default();
        if dev.info().sdk >= 30 || loc.is_in_shared_storage() {
            return Ok(found);
        }
        let find = Cmd::new("find")
            .args([folder, "-type", "l", "-size", LONG])
            .args(["-exec", "sh", "-c", READ_LINKS_SCRIPT, "sh", "{}", "+"])
            .root()
            .confirmed();
        let out = dev.run(&find)?;
        if out.code == 0 && !out.is_confirmed() {
            return Err(Error::DeviceGone(dev.info().serial.clone()));
        }
        let whole = (out.code == 0).then(|| records(&out.stdout)).flatten();
        let Some(links) = whole else {
            found.unread = Some(match one_line(&out.stderr) {
                why if why.is_empty() => {
                    format!("the phone's answer is not whole (find exit {})", out.code)
                }
                why => why,
            });
            return Ok(found);
        };
        let mut room = MAX_PATTERN_BYTES;
        for [date, path, target] in links {
            if target.len() < 100 {
                continue; // tar stores it, and it takes no room from the others
            }
            let path = String::from_utf8_lossy(path);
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
                mtime: String::from_utf8_lossy(date).parse().unwrap_or(0),
                target: target.to_vec(),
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
            let source = writer.source();
            let kind =
                phone_tar::link_kind(&link.path, &link.target, own_folders, warnings, source);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_whose_record_is_not_whole_is_never_mixed_up_with_another() {
        let (one, two): (&[u8], &[u8]) = (b"1\0/d/a\0to a\0\0", b"2\0/d/b\0to b\0\0");
        let read = |parts: &[&[u8]]| records(&parts.concat()).map(|found| found.len());
        assert_eq!(read(&[b"@ok\n"]), Some(0));
        assert_eq!(read(&[one, two, b"@ok\n"]), Some(2));
        // The script can stop before the target and after it.
        let ends: [&[u8]; 2] = [b"1\0/d/a\0", b"1\0/d/a\0to a"];
        for part in ends {
            assert_eq!(read(&[part, two, b"@ok\n"]), None);
            assert_eq!(read(&[two, part, b"@ok\n"]), None);
            assert_eq!(read(&[part, part, two, b"@ok\n"]), None);
        }
    }
}
