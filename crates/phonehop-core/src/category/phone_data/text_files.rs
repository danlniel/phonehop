//! The files inside the parts of contacts, calls, calendar and messages.

use std::io::Read;

use crate::format::PartInfo;
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::time::now_secs;
use crate::{Error, Result};

/// A tar entry needs its size first, and what an encrypted backup holds never lies on the disk
/// as plain text. So text is collected in memory, and cut into files of about this size.
const FILE_BYTES: usize = 8 * 1024 * 1024;
/// phonehop writes no larger ones: a single entry with a photo, or one calendar.
const MOST_BYTES: u64 = 256 * 1024 * 1024;

pub fn append(w: &mut PartSeriesWriter, path: String, data: &[u8]) -> Result<()> {
    let size = data.len() as u64;
    let kind = EntryKind::File { size };
    let meta = EntryMeta {
        path,
        mtime: now_secs(),
        mode: 0o600,
        kind,
    };
    w.append(&meta, &mut &data[..])
}

/// `calls/0001.jsonl`, `calls/0002.jsonl`, …
pub struct TextFiles {
    folder: &'static str,
    extension: &'static str,
    limit: usize,
    written: u32,
    text: String,
}

impl TextFiles {
    pub fn new(folder: &'static str, extension: &'static str) -> Self {
        Self::with_limit(folder, extension, FILE_BYTES)
    }

    fn with_limit(folder: &'static str, extension: &'static str, limit: usize) -> Self {
        TextFiles {
            folder,
            extension,
            limit,
            written: 0,
            text: String::new(),
        }
    }

    /// Adds an entry. It is never cut in two.
    pub fn push(&mut self, w: &mut PartSeriesWriter, entry: &str) -> Result<()> {
        if self.text.len() + entry.len() > self.limit {
            self.finish(w)?;
        }
        self.text.push_str(entry);
        Ok(())
    }

    /// Writes what is left. Without any text there is no file.
    pub fn finish(&mut self, w: &mut PartSeriesWriter) -> Result<()> {
        if self.text.is_empty() {
            return Ok(());
        }
        self.written += 1;
        let path = format!("{}/{:04}.{}", self.folder, self.written, self.extension);
        append(w, path, std::mem::take(&mut self.text).as_bytes())
    }
}

/// Every file of the series, from the first to the last; the checksums first.
pub fn each_file(
    series: &SeriesReader,
    mut each: impl FnMut(&str, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    series.verify()?;
    for part in series.parts() {
        files_of(series, part, &mut each)?;
    }
    Ok(())
}

/// Like `each_file`, but passes over a damaged part and gives the names of those. For an
/// export: nothing is written to a phone, and what is whole is worth having.
pub fn each_sound_file(
    series: &SeriesReader,
    mut each: impl FnMut(&str, &mut dyn Read) -> Result<()>,
) -> Result<Vec<String>> {
    let mut damaged = Vec::new();
    for part in series.parts() {
        if series.is_sound(part)? {
            files_of(series, part, &mut each)?;
        } else {
            damaged.push(part.path.clone());
        }
    }
    Ok(damaged)
}

fn files_of(
    series: &SeriesReader,
    part: &PartInfo,
    each: &mut dyn FnMut(&str, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let mut archive = series.open(part)?;
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_file() {
            let name = safe_rel_path(&entry.path()?.to_string_lossy())?;
            each(&name, &mut entry)?;
        }
    }
    Ok(())
}

/// Whether this phonehop knows the file. A later version may put others beside `calls/0001.jsonl`.
pub fn is_ours(name: &str, folder: &str, extension: &str) -> bool {
    name.split_once('/').is_some_and(|(f, file)| {
        f == folder && file.rsplit_once('.').is_some_and(|(_, e)| e == extension)
    })
}

pub fn read_all(file: &mut dyn Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    file.take(MOST_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MOST_BYTES {
        return Err(Error::Format("a file in the backup is too large".into()));
    }
    Ok(data)
}

pub fn read_text(file: &mut dyn Read) -> Result<String> {
    String::from_utf8(read_all(file)?)
        .map_err(|_| Error::Format("a file in the backup is not text".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::model::category::CategoryId;
    use crate::test_support::part_spec;

    #[test]
    fn text_is_cut_between_entries_and_read_back_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "calls", CategoryId::Calls));
        let mut files = TextFiles::with_limit("calls", "jsonl", 10);
        for piece in [
            "aaaa\n",
            "bbbb\n",
            "cccc\n",
            "a line that is longer than the limit\n",
        ] {
            files.push(&mut w, piece).unwrap();
        }
        files.finish(&mut w).unwrap();
        let parts = w.finish().unwrap();
        let mut seen = Vec::new();
        each_file(
            &SeriesReader::new(tmp.path(), &parts, None),
            |name, file| {
                seen.push((name.to_string(), read_text(file)?));
                Ok(())
            },
        )
        .unwrap();
        let names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["calls/0001.jsonl", "calls/0002.jsonl", "calls/0003.jsonl"]
        );
        assert_eq!(seen[0].1, "aaaa\nbbbb\n");
    }

    /// Nothing of a damaged series reaches the phone.
    #[test]
    fn a_damaged_part_is_found_before_the_first_file_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "calls", CategoryId::Calls));
        append(&mut w, "calls/0001.jsonl".into(), b"{}\n").unwrap();
        let mut parts = w.finish().unwrap();
        parts[0].sha256 = "0".repeat(64);
        let mut read = 0;
        let result = each_file(&SeriesReader::new(tmp.path(), &parts, None), |_, _| {
            read += 1;
            Ok(())
        });
        assert!(matches!(result, Err(Error::Checksum(_))), "{result:?}");
        assert_eq!(read, 0);
    }

    /// The old phone may be gone, so an export takes what is whole.
    #[test]
    fn an_export_passes_over_a_damaged_part_and_names_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = part_spec(tmp.path(), "calls", CategoryId::Calls);
        spec.split_bytes = 1;
        let mut w = PartSeriesWriter::new(spec);
        for path in ["calls/0001.jsonl", "calls/0002.jsonl"] {
            append(&mut w, path.into(), b"{}\n").unwrap();
        }
        let parts = w.finish().unwrap();
        assert_eq!(parts.len(), 2, "{parts:?}");
        std::fs::write(tmp.path().join(&parts[0].path), b"damaged").unwrap();
        let mut seen = Vec::new();
        let damaged = each_sound_file(&SeriesReader::new(tmp.path(), &parts, None), |name, _| {
            seen.push(name.to_string());
            Ok(())
        });
        assert_eq!(damaged.unwrap(), [parts[0].path.as_str()]);
        assert_eq!(seen, ["calls/0002.jsonl"]);
    }
}
