//! Photos, files and app media of a backup as plain files on this computer.

use std::collections::HashSet;
use std::io;

use crate::counting_reader::CountingReader;
use crate::export_dir::{ExportDir, Exported};
use crate::format::part_reader::SeriesReader;
use crate::format::safe_path::safe_rel_path;
use crate::local_time::Zone;
use crate::model::category::{APP_MEDIA_DIR, CategoryId};
use crate::stop::StopFlag;
use crate::{Error, Result};

/// Where a file goes. Photos: the phone's folder, then the month of the file's date.
fn place(path: &str, category: CategoryId, date: u64, zone: &Zone) -> String {
    match category {
        CategoryId::Photos => {
            let month = zone.month(i64::try_from(date).unwrap_or(i64::MAX));
            match path.rsplit_once('/') {
                Some((folder, name)) => format!("Photos/{folder}/{month}/{name}"),
                None => format!("Photos/{month}/{path}"),
            }
        }
        CategoryId::AppMedia => {
            let rest = path.strip_prefix(APP_MEDIA_DIR).unwrap_or(path);
            format!("App media/{}", rest.trim_start_matches('/'))
        }
        _ => format!("Files/{path}"),
    }
}

/// Writes the files of one series. `folder`: the folder of the phone that it holds, or a file
/// that lies beside the folders.
pub fn export(
    series: &SeriesReader,
    category: CategoryId,
    folder: &str,
    out: &mut ExportDir,
    zone: &Zone,
    progress: &mut dyn FnMut(u64),
    stop: &StopFlag,
) -> Result<Exported> {
    let mut done = Exported::default();
    let mut seen = HashSet::new();
    let (mut links, mut twice) = (0u64, 0u64);
    for part in series.parts() {
        if !series.is_sound(part)? {
            done.damaged.push(part.path.clone());
            continue;
        }
        let mut archive = series.open(part)?;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                continue;
            }
            if !kind.is_file() {
                links += 1;
                continue;
            }
            if stop.is_set() {
                return Err(Error::Stopped);
            }
            let path = safe_rel_path(&entry.path()?.to_string_lossy())?;
            let below = path.strip_prefix(folder);
            if !below.is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
                return Err(Error::UnsafePath(path));
            }
            if !seen.insert(path.clone()) {
                twice += 1;
                continue;
            }
            let date = entry.header().mtime()?;
            let size = entry.size();
            let mut content = CountingReader {
                inner: &mut entry,
                progress: &mut *progress,
            };
            let mut file = match out.begin(&place(&path, category, date, zone)) {
                Ok(file) => file,
                // Too long, for example. Nobody can give a file in a backup another name.
                Err(e) if out.refused(&e) => {
                    done.refused.push(path);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let copied = io::copy(&mut content, &mut file).map_err(Error::from);
            match copied.and_then(|_| out.finish(file, Some(date))) {
                Ok(_) => {
                    done.count += 1;
                    done.bytes += size;
                }
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::FileTooLarge => {
                    done.failed.push(path);
                }
                Err(e) => return Err(e),
            }
        }
    }
    if links > 0 {
        done.warnings.push(format!(
            "{links} link(s) were left out: they only point to other files"
        ));
    }
    if twice > 0 {
        done.warnings.push(format!(
            "{twice} file(s) are in the backup twice; the first one was taken"
        ));
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::atomic_file::small_disk::{self, SmallDisk};
    use crate::format::part_writer::PartSeriesWriter;
    use crate::format::tar_entry::{EntryKind, EntryMeta};
    use crate::test_support::part_spec;

    /// Exports a part of `DCIM` that holds these entries. A text that begins with `->` is a link.
    fn export_of(entries: &[(&str, &str)]) -> (tempfile::TempDir, Result<Exported>) {
        export_after(entries, |_| {})
    }

    /// The same, after something happened to the folder of the export. What `happens` gives
    /// lives until the export is done.
    fn export_after<T>(
        entries: &[(&str, &str)],
        happens: impl FnOnce(&Path) -> T,
    ) -> (tempfile::TempDir, Result<Exported>) {
        let tmp = tempfile::tempdir().unwrap();
        let spec = part_spec(tmp.path(), "media/DCIM", CategoryId::Photos);
        let mut w = PartSeriesWriter::new(spec);
        for (path, text) in entries {
            let kind = match text.strip_prefix("->") {
                Some(target) => EntryKind::Symlink {
                    target: target.into(),
                },
                None => EntryKind::File {
                    size: text.len() as u64,
                },
            };
            let size = kind.file_size().unwrap_or(0) as usize;
            let entry = EntryMeta {
                path: path.to_string(),
                mtime: 1_600_000_000,
                mode: 0o644,
                kind,
            };
            w.append(&entry, &mut &text.as_bytes()[..size]).unwrap();
        }
        let parts = w.finish().unwrap();
        let series = SeriesReader::new(tmp.path(), &parts, None);
        let mut out = ExportDir::create(tmp.path(), "x_export").unwrap();
        let _happened = happens(out.root());
        let zone = Zone::from_rule("UTC0");
        let done = export(
            &series,
            CategoryId::Photos,
            "DCIM",
            &mut out,
            &zone,
            &mut |_| {},
            &StopFlag::default(),
        );
        (tmp, done)
    }

    #[test]
    fn a_file_that_comes_twice_is_written_once() {
        let (tmp, done) = export_of(&[("DCIM/a.jpg", "first"), ("DCIM/a.jpg", "second")]);
        let done = done.unwrap();
        assert_eq!((done.count, done.bytes), (1, 5));
        assert_eq!(done.warnings.len(), 1, "{done:?}");
        assert!(done.warnings[0].contains("twice"), "{done:?}");
        let folder = tmp.path().join("x_export/Photos/DCIM/2020-09");
        assert_eq!(std::fs::read(folder.join("a.jpg")).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
    }

    #[test]
    fn a_link_is_left_out_and_counted() {
        let (tmp, done) = export_of(&[("DCIM/a.jpg", "x"), ("DCIM/b.jpg", "->a.jpg")]);
        let done = done.unwrap();
        assert_eq!(done.count, 1);
        assert_eq!(done.warnings.len(), 1, "{done:?}");
        assert!(done.warnings[0].starts_with("1 link(s)"), "{done:?}");
        let folder = tmp.path().join("x_export/Photos/DCIM/2020-09");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
    }

    /// Its names are not what is wrong then.
    #[test]
    fn a_drive_that_is_gone_refuses_no_names() {
        let (_tmp, done) = export_after(&[("DCIM/a.jpg", "x")], |out| {
            std::fs::remove_dir(out).unwrap();
        });
        assert!(matches!(done, Err(Error::Io(_))), "{done:?}");
    }

    /// A drive can be too full for even an empty file. That is no name's fault, and it ends the
    /// job.
    #[test]
    fn a_full_disk_refuses_no_names() {
        let (_tmp, done) = export_after(&[("DCIM/a.jpg", "x"), ("DCIM/b.jpg", "y")], |out| {
            let disk = SmallDisk::new(out, u64::MAX);
            small_disk::refuse_all(io::ErrorKind::StorageFull);
            disk
        });
        let full = matches!(&done, Err(e) if e.ends_job());
        assert!(full, "{done:?}");
    }

    /// A phone can have a file where most have the folder `DCIM`.
    #[test]
    fn a_file_named_like_the_folder_has_no_folder_of_its_own() {
        let (tmp, done) = export_of(&[("DCIM", "x")]);
        assert_eq!(done.unwrap().count, 1);
        let file = tmp.path().join("x_export/Photos/2020-09/DCIM");
        assert_eq!(std::fs::read(file).unwrap(), b"x");
    }

    /// Anyone can make a backup: a part may hold only what its name says.
    #[test]
    fn a_file_of_another_folder_is_refused() {
        for path in ["Download/a.jpg", "DCIM2/a.jpg"] {
            let (_tmp, done) = export_of(&[(path, "x")]);
            assert!(matches!(done, Err(Error::UnsafePath(_))), "{done:?}");
        }
    }
}
