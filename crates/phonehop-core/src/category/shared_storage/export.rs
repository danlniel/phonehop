//! Photos, files and app media of a backup as plain files on this computer.

use std::collections::HashSet;
use std::io::{self, Read};

use crate::category::shared_storage::restore::{Entries, IphoneFolder};
use crate::counting_reader::CountingReader;
use crate::export_dir::{ExportDir, Exported};
use crate::format::part_reader::SeriesReader;
use crate::format::safe_path::safe_rel_path;
use crate::iphone::CAMERA_ROLL;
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

/// Writes the files of one item into the folder of the export.
struct Writer<'a> {
    category: CategoryId,
    folder: &'a str,
    out: &'a mut ExportDir,
    zone: &'a Zone,
    progress: &'a mut dyn FnMut(u64),
    stop: &'a StopFlag,
    done: Exported,
    seen: HashSet<String>,
    links: u64,
    twice: u64,
}

impl Writer<'_> {
    fn file(&mut self, path: String, date: u64, size: u64, content: &mut dyn Read) -> Result<()> {
        if self.stop.is_set() {
            return Err(Error::Stopped);
        }
        let below = path.strip_prefix(self.folder);
        if !below.is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
            return Err(Error::UnsafePath(path));
        }
        if !self.seen.insert(path.clone()) {
            self.twice += 1;
            return Ok(());
        }
        let mut content = CountingReader {
            inner: content,
            progress: &mut *self.progress,
        };
        let to = place(&path, self.category, date, self.zone);
        let mut file = match self.out.begin(&to) {
            Ok(file) => file,
            // The drive takes the file under no name: its folder can have too long a path.
            Err(e) if self.out.refused(&e) => {
                self.done.refused.push(path);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let copied = io::copy(&mut content, &mut file).map_err(Error::from);
        match copied.and_then(|_| self.out.finish(file, Some(date))) {
            Ok(_) => {
                self.done.count += 1;
                self.done.bytes += size;
            }
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::FileTooLarge => {
                self.done.failed.push(path);
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn backup(&mut self, series: &SeriesReader) -> Result<()> {
        for part in series.parts() {
            if !series.is_sound(part)? {
                self.done.damaged.push(part.path.clone());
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
                    self.links += 1;
                    continue;
                }
                let path = safe_rel_path(&entry.path()?.to_string_lossy())?;
                let (date, size) = (entry.header().mtime()?, entry.size());
                self.file(path, date, size, &mut entry)?;
            }
        }
        Ok(())
    }

    fn iphone(&mut self, from: &IphoneFolder) -> Result<()> {
        for photo in from.files() {
            // The empty file only keeps Android's gallery away.
            let Some(path) = &photo.from else { continue };
            let to = safe_rel_path(&photo.to)?;
            match from.backup.open_file(CAMERA_ROLL, path) {
                Ok(mut file) => self.file(to, photo.taken, file.len(), &mut file)?,
                Err(_) => self.done.unread.push(to),
            }
        }
        Ok(())
    }
}

/// Writes the files of one item. `folder`: the folder of the phone that it holds, or a file that
/// lies beside the folders.
pub fn export(
    entries: &Entries,
    category: CategoryId,
    folder: &str,
    out: &mut ExportDir,
    zone: &Zone,
    progress: &mut dyn FnMut(u64),
    stop: &StopFlag,
) -> Result<Exported> {
    let mut w = Writer {
        category,
        folder,
        out,
        zone,
        progress,
        stop,
        done: Exported::default(),
        seen: HashSet::new(),
        links: 0,
        twice: 0,
    };
    match entries {
        Entries::Backup(series) => w.backup(series)?,
        Entries::Iphone(from) => w.iphone(from)?,
        Entries::Phone(_) => return Err(Error::Usage("an export needs a backup".into())),
    }
    let Writer {
        mut done,
        links,
        twice,
        ..
    } = w;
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
    use crate::category::shared_storage::iphone::Photo;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::format::tar_entry::{EntryKind, EntryMeta};
    use crate::iphone::IphoneBackup;
    use crate::iphone::test_backup::TestBackup;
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
            &Entries::Backup(series),
            CategoryId::Photos,
            "DCIM",
            &mut out,
            &zone,
            &mut |_| {},
            &StopFlag::default(),
        );
        (tmp, done)
    }

    /// Without the `.nomedia` that is for Android's gallery.
    #[test]
    fn photos_of_an_iphone_go_by_month() {
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new()
            .file(CAMERA_ROLL, "Media/DCIM/1.HEIC", b"one", 1)
            .write(tmp.path());
        let backup = IphoneBackup::open(tmp.path(), None, &StopFlag::default()).unwrap();
        let photo = |from: Option<&str>, to: &str| Photo {
            from: from.map(str::to_string),
            to: to.into(),
            taken: 1_600_000_000,
            bytes: 3,
        };
        let photos = [
            photo(None, "DCIM/.nomedia"),
            photo(Some("Media/DCIM/1.HEIC"), "DCIM/100APPLE/1.HEIC"),
            photo(Some("Media/DCIM/3.JPG"), "DCIM/100APPLE/3.JPG"),
        ];
        let entries = Entries::Iphone(IphoneFolder {
            backup: &backup,
            photos: &photos,
            folder: "DCIM".into(),
        });
        let mut out = ExportDir::create(tmp.path(), "x_export").unwrap();
        let done = export(
            &entries,
            CategoryId::Photos,
            "DCIM",
            &mut out,
            &Zone::from_rule("UTC0"),
            &mut |_| {},
            &StopFlag::default(),
        );
        let done = done.unwrap();
        assert_eq!((done.count, done.bytes), (1, 3));
        assert_eq!(done.unread, ["DCIM/100APPLE/3.JPG"]);
        let folder = tmp.path().join("x_export/Photos/DCIM/100APPLE/2020-09");
        assert_eq!(std::fs::read(folder.join("1.HEIC")).unwrap(), b"one");
        assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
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
