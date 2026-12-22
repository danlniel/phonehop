//! Copies the folders of shared storage into the backup.

use crate::category::phone_tar::{self, Copied};
use crate::category::shared_storage::TopFolder;
use crate::category::shared_storage::exclude::{PhoneSkips, is_excluded};
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::EntryMeta;
use crate::{Error, Result};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BackupStats {
    pub files: u64,
    pub bytes: u64,
    /// Files left out by the exclude rules, on the phone or here.
    pub excluded: u64,
    pub warnings: Vec<String>,
}

pub fn backup(
    dev: &dyn Device,
    top: &TopFolder,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    skips: &PhoneSkips,
    progress: &mut dyn FnMut(u64),
) -> Result<BackupStats> {
    let (mut stats, mut copied) = stream_top(dev, top, writer, excludes, &skips.patterns, progress);
    let refused = matches!(copied.end, Err(Error::Command { .. })) && copied.received == 0;
    if refused && !skips.patterns.is_empty() {
        // Nothing came at all: an old tar without `--exclude`. The computer filters then.
        (stats, copied) = stream_top(dev, top, writer, excludes, &[], progress);
    } else {
        stats.excluded += skips.files;
    }
    let out = copied.end?;
    if out.code != 0 {
        stats.warnings.push(format!(
            "some files in {} could not be read (tar exit {}): {}",
            top.name,
            out.code,
            out.stderr.trim()
        ));
    }
    Ok(stats)
}

/// One `tar -c` of a top folder on the phone, written to `writer`.
fn stream_top(
    dev: &dyn Device,
    top: &TopFolder,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    patterns: &[String],
    progress: &mut dyn FnMut(u64),
) -> (BackupStats, Copied) {
    // `./` keeps a folder named like `-x` from being read as a tar option.
    let operand = format!("./{}", top.name);
    let cmd = Cmd::new("tar")
        .args(["-c", "-f", "-", "-C", STORAGE_ROOT])
        .args(patterns.iter().flat_map(|p| ["--exclude", p.as_str()]))
        .arg(operand);
    let mut stats = BackupStats::default();
    let copied = phone_tar::copy(dev, &cmd, writer, progress, |entry| {
        let raw = entry.path()?.to_string_lossy().to_string();
        let Ok(rel) = safe_rel_path(&raw) else {
            stats
                .warnings
                .push(format!("skipped unsafe path from phone: {raw}"));
            return Ok(None);
        };
        if is_excluded(&rel, excludes) {
            if !entry.header().entry_type().is_dir() {
                stats.excluded += 1;
            }
            return Ok(None);
        }
        let Some(kind) = phone_tar::entry_kind(entry, &rel, &mut stats.warnings)? else {
            return Ok(None);
        };
        if let Some(size) = kind.file_size() {
            stats.files += 1;
            stats.bytes += size;
        }
        Ok(Some(EntryMeta {
            path: rel,
            mtime: entry.header().mtime().unwrap_or(0),
            mode: entry.header().mode().unwrap_or(0o660),
            kind,
        }))
    });
    (stats, copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::shared_storage::tests::{R, back_up, backup_of, phone, with_files};
    use crate::fake_phone::FakeDevice;
    use crate::format::part_reader::open_part;
    use crate::model::category::CategoryId;
    use crate::test_support::part_spec;
    use std::io::Read;

    #[test]
    fn backs_up_a_folder_skipping_excluded_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = phone();
        let top = TopFolder {
            name: "DCIM".into(),
            category: CategoryId::Photos,
            bytes: 0,
        };
        let spec = part_spec(tmp.path(), "media/DCIM", CategoryId::Photos);
        let mut w = PartSeriesWriter::new(spec);
        let mut seen = 0u64;
        let stats = backup(&dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |n| {
            seen += n
        })
        .unwrap();
        let parts = w.finish().unwrap();
        assert_eq!((stats.files, stats.bytes, stats.excluded), (1, 6, 2));
        assert_eq!(seen, 6);
        let mut ar = open_part(tmp.path(), &parts[0], None).unwrap();
        let mut got = Vec::new();
        for e in ar.entries().unwrap() {
            let mut e = e.unwrap();
            let p = e.path().unwrap().to_string_lossy().to_string();
            let mut data = Vec::new();
            e.read_to_end(&mut data).unwrap();
            got.push((p, data, e.header().mtime().unwrap()));
        }
        assert!(got.contains(&(
            "DCIM/Camera/a.jpg".to_string(),
            b"jpeg-a".to_vec(),
            1_600_000_000
        )));
        assert!(
            got.iter()
                .all(|(p, _, _)| !p.contains(".thumbnails") && !p.contains(".trashed-"))
        );
    }

    #[test]
    fn an_excluded_folder_is_skipped_on_the_phone() {
        let d = with_files(&[
            "DCIM/Camera/a.jpg",
            "DCIM/Camera/sub/b.jpg",
            "DCIM/Camera2/c.jpg",
            "DCIM/x/Camera/d.jpg",
        ]);
        let (stats, files, bytes, tars) = back_up(&d, "DCIM", &["DCIM/Camera"]);
        assert_eq!(files, ["DCIM/Camera2/c.jpg", "DCIM/x/Camera/d.jpg"]);
        assert_eq!((stats.files, stats.excluded, bytes), (2, 2, 10));
        assert_eq!(tars.len(), 1);
        assert!(tars[0].contains("--exclude ./DCIM/Camera "), "{tars:?}");
    }

    #[test]
    fn a_phone_without_tar_exclude_still_gives_everything_else() {
        let d = with_files(&["DCIM/Camera/a.jpg", "DCIM/k.jpg"]);
        d.no_tar_exclude();
        let (stats, files, bytes, tars) = back_up(&d, "DCIM", &["DCIM/Camera"]);
        assert_eq!(files, ["DCIM/k.jpg"]);
        assert_eq!((stats.files, bytes), (1, 5));
        assert!(
            stats.excluded == 1 && stats.warnings.is_empty(),
            "{stats:?}"
        );
        assert_eq!(
            tars.len(),
            2,
            "tried with, then without --exclude: {tars:?}"
        );
    }

    #[test]
    fn a_path_that_is_also_a_folder_is_never_sent_as_a_file() {
        // The second name holds a line break, so the listing shows a file `Music/x.iso` too.
        let d = with_files(&["Music/x.iso/keep.txt", "Music/x.iso\n1 2 y"]);
        let (_, files, _, _) = back_up(&d, "Music", &["*.iso"]);
        assert!(
            files.contains(&"Music/x.iso/keep.txt".to_string()),
            "{files:?}"
        );
    }

    #[test]
    fn a_tar_that_skipped_everything_but_failed_is_not_run_again() {
        let d = with_files(&["Movies/a/b.mp4"]);
        d.set_tar_exit(1);
        let (stats, files, _, tars) = back_up(&d, "Movies", &["*.mp4"]);
        assert!(files.is_empty());
        assert_eq!(
            (tars.len(), stats.excluded, stats.warnings.len()),
            (1, 1, 1)
        );
    }

    /// Backs up one folder without any rules.
    fn try_backup(dev: &FakeDevice, name: &str) -> Result<BackupStats> {
        let tmp = tempfile::tempdir().unwrap();
        let top = TopFolder {
            name: name.into(),
            category: CategoryId::Files,
            bytes: 0,
        };
        let spec = part_spec(tmp.path(), &format!("media/{name}"), CategoryId::Files);
        let mut w = PartSeriesWriter::new(spec);
        backup(dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |_| {})
    }

    #[test]
    fn a_missing_folder_and_a_lost_phone_are_errors() {
        let dev = phone();
        let gone = try_backup(&dev, "Nope");
        assert!(
            matches!(gone, Err(Error::Command { code: 1, .. })),
            "{gone:?}"
        );
        dev.disconnect_next(1);
        let lost = try_backup(&dev, "Download");
        assert!(matches!(lost, Err(Error::DeviceGone(_))), "{lost:?}");
    }

    #[test]
    fn an_archive_without_its_end_is_never_whole() {
        let dev = with_files(&["Music/a.mp3", "Music/b/c.mp3"]);
        // Folder, file, folder, file, each file with one block of data, and the end.
        let whole = 6 * 512 + 1024;
        for at in (0..whole).step_by(256) {
            dev.end_next_backup_after(at, 0);
            let r = try_backup(&dev, "Music");
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{at}: {r:?}");
            dev.end_next_backup_after(at, 137);
            let r = try_backup(&dev, "Music");
            assert!(
                matches!(r, Err(Error::Command { code: 137, .. })),
                "{at}: {r:?}"
            );
        }
        dev.end_next_backup_after(whole, 0);
        assert_eq!(try_backup(&dev, "Music").unwrap().files, 2);
    }

    #[test]
    fn a_whole_archive_from_a_tar_with_errors_is_a_warning() {
        let dev = with_files(&["Music/a.mp3"]);
        dev.set_tar_exit(1);
        let stats = try_backup(&dev, "Music").unwrap();
        assert_eq!((stats.files, stats.warnings.len()), (1, 1), "{stats:?}");
    }

    #[test]
    fn a_top_folder_named_like_an_option_is_backed_up() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34);
        dev.put_file(&format!("{R}/-notes/todo.txt"), b"todo", 7);
        let parts = backup_of(&dev, tmp.path(), "-notes");
        let mut ar = open_part(tmp.path(), &parts[0], None).unwrap();
        let names: Vec<String> = ar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["-notes", "-notes/todo.txt"]);
    }
}
