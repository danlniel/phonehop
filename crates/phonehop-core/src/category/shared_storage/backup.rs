//! Copies the folders of shared storage into the backup.

use crate::Result;
use crate::category::phone_tar;
use crate::category::shared_storage::TopEntry;
use crate::category::shared_storage::exclude::{PhoneSkips, is_excluded};
use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, STORAGE_ROOT};
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::EntryMeta;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SeriesStats {
    pub files: u64,
    pub bytes: u64,
    /// Files left out by the exclude rules, on the phone or here.
    pub excluded: u64,
    pub warnings: Vec<String>,
}

pub fn backup_series(
    dev: &dyn Device,
    top: &TopEntry,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    skips: &PhoneSkips,
    progress: &mut dyn FnMut(u64),
) -> Result<SeriesStats> {
    let (mut stats, mut out, received) =
        stream_top(dev, top, writer, excludes, &skips.patterns, progress)?;
    if out.code != 0 && received == 0 && !skips.patterns.is_empty() {
        // Nothing came at all: an old tar without `--exclude`. The computer filters then.
        (stats, out, _) = stream_top(dev, top, writer, excludes, &[], progress)?;
    } else {
        stats.excluded += skips.files;
    }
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

/// One `tar -c` of a top folder on the phone, written to `writer`. Also says how many bytes
/// the phone sent.
fn stream_top(
    dev: &dyn Device,
    top: &TopEntry,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    patterns: &[String],
    progress: &mut dyn FnMut(u64),
) -> Result<(SeriesStats, CmdOutput, u64)> {
    // `./` keeps a folder named like `-x` from being read as a tar option.
    let operand = format!("./{}", top.name);
    let cmd = Cmd::new("tar")
        .args(["-c", "-f", "-", "-C", STORAGE_ROOT])
        .args(patterns.iter().flat_map(|p| ["--exclude", p.as_str()]))
        .arg(operand);
    let mut stats = SeriesStats::default();
    let (out, received) = phone_tar::copy(dev, &cmd, writer, progress, |entry| {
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
    })?;
    Ok((stats, out, received))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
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
        let top = TopEntry {
            name: "DCIM".into(),
            category: CategoryId::Photos,
            bytes: 0,
        };
        let spec = part_spec(tmp.path(), "media/DCIM", CategoryId::Photos);
        let mut w = PartSeriesWriter::new(spec);
        let mut seen = 0u64;
        let stats = backup_series(&dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |n| {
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

    #[test]
    fn missing_folder_is_a_warning_and_disconnect_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = phone();
        let spec = |s: &str| part_spec(tmp.path(), s, CategoryId::Files);
        let gone = TopEntry {
            name: "Nope".into(),
            category: CategoryId::Files,
            bytes: 0,
        };
        let mut w = PartSeriesWriter::new(spec("media/Nope"));
        let stats = backup_series(
            &dev,
            &gone,
            &mut w,
            &[],
            &PhoneSkips::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(stats.files, 0);
        assert_eq!(stats.warnings.len(), 1);
        w.abort();

        dev.disconnect_next(1);
        let top = TopEntry {
            name: "Download".into(),
            category: CategoryId::Files,
            bytes: 0,
        };
        let mut w = PartSeriesWriter::new(spec("media/Download"));
        assert!(matches!(
            backup_series(&dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |_| {}),
            Err(Error::DeviceGone(_))
        ));
        w.abort();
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
