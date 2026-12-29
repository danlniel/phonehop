//! Copies the folders of shared storage into the backup.

use crate::category::phone_tar::{
    self, Copied, MAX_PATTERN_BYTES, StoredNames, pattern_bytes, tar_pattern,
};
use crate::category::shared_storage::TopFolder;
use crate::category::shared_storage::exclude::{PhoneSkips, is_excluded};
use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, STORAGE_ROOT};
use crate::error::one_line;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::{Error, Result};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BackupStats {
    pub files: u64,
    pub bytes: u64,
    /// Files left out by the exclude rules, on the phone or here.
    pub excluded: u64,
    pub warnings: Vec<String>,
}

/// How often a folder is read again because Android 9 or 10 could not open a file in it.
const MAX_READS: usize = 5;

pub fn backup(
    dev: &dyn Device,
    top: &TopFolder,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    skips: &PhoneSkips,
    progress: &mut dyn FnMut(u64),
) -> Result<BackupStats> {
    let mut patterns = skips.patterns.clone();
    let mut excluded = skips.files;
    let mut unreadable: Vec<String> = Vec::new();
    // A folder that is read again counts from zero, but `progress` only ever goes on.
    let mut shown = 0;
    for read in 1.. {
        let mut done = 0;
        let mut progress = |n: u64| {
            done += n;
            if done > shown {
                progress(done - shown);
                shown = done;
            }
        };
        let (mut stats, copied) = stream_top(dev, top, writer, excludes, &patterns, &mut progress);
        let refused = matches!(copied.end, Err(Error::Command { .. })) && copied.received == 0;
        if refused && !patterns.is_empty() && unreadable.is_empty() {
            // Nothing came at all: an old tar without `--exclude`. The computer filters then.
            (patterns, excluded) = (Vec::new(), 0);
            continue;
        }
        if !copied.unopened.is_empty() && read < MAX_READS {
            if let Some(more) = leave_out(&copied.unopened, &mut patterns) {
                unreadable.extend(more);
                writer.start_over();
                continue;
            }
        }
        let out = copied.end?;
        stats.excluded += excluded;
        if stats.files == 0 {
            if let Some(why) = why_nothing_came(&out, &unreadable, excludes, stats.excluded) {
                return Err(Error::Phone(format!(
                    "the phone could not read any file in {}: {why}",
                    top.name
                )));
            }
        }
        stats.warnings.extend(
            unreadable
                .iter()
                .map(|rel| format!("the phone could not open {rel}, so it is not in the backup")),
        );
        if out.code != 0 {
            stats.warnings.push(format!(
                "some files in {} could not be read (tar exit {}): {}",
                top.name,
                out.code,
                one_line(&out.stderr)
            ));
        }
        return Ok(stats);
    }
    unreachable!("the last read returns")
}

/// Why a folder of which no file came is not backed up. None when nothing is missing: it has
/// no files, or the rules leave them all out.
fn why_nothing_came(
    out: &CmdOutput,
    unreadable: &[String],
    excludes: &[String],
    excluded: u64,
) -> Option<String> {
    let mut named = unreadable.to_vec();
    match phone_tar::unread(&out.stderr) {
        Some(files) => named.extend(files),
        None => return Some(one_line(&out.stderr)),
    }
    if named.is_empty() {
        return (out.code != 0 && excluded == 0).then(|| one_line(&out.stderr));
    }
    named.retain(|file| safe_rel_path(file).is_ok_and(|rel| !is_excluded(&rel, excludes)));
    (!named.is_empty()).then(|| phone_tar::name_some(&named))
}

/// Adds patterns for `files`, which tar named, and returns their paths. None when one of them
/// has no pattern or was left out already, or when they are too many for one command.
fn leave_out(files: &[String], patterns: &mut Vec<String>) -> Option<Vec<String>> {
    let mut all = patterns.clone();
    let mut paths = Vec::new();
    for file in files {
        let rel = safe_rel_path(file).ok()?;
        let pattern = tar_pattern(&rel).filter(|p| !all.contains(p))?;
        all.push(pattern);
        paths.push(rel);
    }
    if all.iter().map(|p| pattern_bytes(p)).sum::<usize>() > MAX_PATTERN_BYTES {
        return None;
    }
    *patterns = all;
    Some(paths)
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
    let source = writer.source();
    let mut names = StoredNames::new("", true, source);
    let copied = phone_tar::copy(dev, &cmd, writer, progress, |entry| {
        let path = entry.path_bytes();
        let raw = String::from_utf8_lossy(&path);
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
        let Some(kind) = phone_tar::entry_kind(entry, &rel, &[], &mut stats.warnings, source)?
        else {
            return Ok(None);
        };
        let is_folder = kind == EntryKind::Dir;
        let rel = names.store(&path, &rel, is_folder, &mut stats.warnings);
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

    /// A line for each file, and a text for people is one line.
    #[test]
    fn what_tar_says_on_several_lines_is_one_line() {
        let dev = with_files(&["Music/a.mp3", "Music/b.mp3", "Music/c.mp3"]);
        dev.tar_cannot_open(&format!("{R}/Music/a.mp3"));
        dev.tar_cannot_open(&format!("{R}/Music/b.mp3"));
        let stats = try_backup(&dev, "Music").unwrap();
        let said = stats.warnings.concat();
        assert!(said.contains("a.mp3") && said.contains("b.mp3"), "{said}");
        assert!(!said.contains('\n'), "{said:?}");
        // It names a file whose name has two lines: then all it said is in the text.
        for sdk in [28, 34] {
            let dev = FakeDevice::android(sdk);
            for name in ["a.jpg", "c\nd.jpg"] {
                dev.put_file(&format!("{R}/DCIM/{name}"), &[1; 700], 1);
                dev.tar_cannot_open(&format!("{R}/DCIM/{name}"));
            }
            let error = try_backup(&dev, "DCIM").unwrap_err().to_string();
            assert!(error.contains("c d.jpg"), "{sdk}: {error:?}");
            assert!(!error.contains('\n'), "{sdk}: {error:?}");
        }
        let error = Error::Command {
            cmd: "tar -c".into(),
            code: 1,
            stderr: "tar: a: Permission denied\r\n\n  tar: b: I/O error\n".into(),
        };
        assert_eq!(
            error.to_string(),
            "phone command `tar -c` failed with code 1: tar: a: Permission denied tar: b: I/O error"
        );
    }

    /// Three photos; tar finds the one in the middle but cannot open it. On Android 9 and 10
    /// the photo after it is then read as the middle one's data.
    #[test]
    fn a_folder_without_one_readable_file_is_an_error() {
        for sdk in [28, 29, 30, 34] {
            let dev = FakeDevice::android(sdk);
            for name in ["a.jpg", "b.jpg"] {
                dev.put_file(&format!("{R}/DCIM/{name}"), &[1; 700], 1);
                dev.tar_cannot_open(&format!("{R}/DCIM/{name}"));
            }
            let error = try_backup(&dev, "DCIM").unwrap_err().to_string();
            assert!(error.contains("DCIM/a.jpg"), "{sdk}: {error}");
        }
        // A folder without files is no error.
        let dev = FakeDevice::android(34);
        dev.put_dir(&format!("{R}/DCIM/empty"), 1);
        let stats = try_backup(&dev, "DCIM").unwrap();
        assert_eq!((stats.files, stats.warnings.len()), (0, 0), "{stats:?}");
        // Unless tar failed and does not say at which file.
        dev.set_tar_exit(1);
        let error = try_backup(&dev, "DCIM").unwrap_err().to_string();
        assert!(error.contains("tar: failed"), "{error}");
    }

    #[test]
    fn a_folder_that_cannot_be_listed_is_an_error_also_when_the_rules_leave_files_out() {
        for sdk in [28, 29, 30, 34] {
            let dev = FakeDevice::android(sdk);
            dev.put_file(&format!("{R}/DCIM/.thumbnails/1"), &[1; 700], 1);
            dev.put_file(&format!("{R}/DCIM/Camera/a.jpg"), &[1; 700], 1);
            dev.tar_cannot_open(&format!("{R}/DCIM/Camera"));
            let error = try_backup(&dev, "DCIM").unwrap_err().to_string();
            assert!(error.contains("DCIM/Camera"), "{sdk}: {error}");
        }
    }

    /// What the rules leave out does not count, neither as saved nor as lost.
    #[test]
    fn only_files_that_the_rules_keep_can_make_a_folder_an_error() {
        for sdk in [28, 29, 30, 34] {
            let result = |unreadable: &str| {
                let dev = FakeDevice::android(sdk);
                for rel in ["DCIM/a.jpg", "DCIM/.thumbnails/1", "DCIM/big.mp4"] {
                    if rel != "DCIM/a.jpg" || rel == unreadable {
                        dev.put_file(&format!("{R}/{rel}"), &[1; 700], 1);
                    }
                }
                dev.tar_cannot_open(&format!("{R}/{unreadable}"));
                let top = TopFolder {
                    name: "DCIM".into(),
                    category: CategoryId::Photos,
                    bytes: 0,
                };
                let rules = ["*.mp4".to_string()];
                let tmp = tempfile::tempdir().unwrap();
                let mut w =
                    PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", top.category));
                backup(
                    &dev,
                    &top,
                    &mut w,
                    &rules,
                    &PhoneSkips::default(),
                    &mut |_| {},
                )
            };
            let error = result("DCIM/a.jpg").unwrap_err().to_string();
            assert!(error.contains("DCIM/a.jpg"), "{sdk}: {error}");
            for left_out in ["DCIM/.thumbnails/1", "DCIM/big.mp4"] {
                let stats = result(left_out).unwrap();
                assert_eq!(
                    (stats.files, stats.warnings.len()),
                    (0, 1),
                    "{sdk}: {stats:?}"
                );
            }
        }
    }

    /// The new phone could keep only one of them.
    #[test]
    fn names_that_differ_only_in_case_once_they_are_text_get_a_number() {
        let dev = FakeDevice::android(34);
        for (file, name) in [("1.jpg", b"\xd6a.jpg"), ("2.jpg", b"\xcaA.jpg")] {
            dev.put_file(&format!("{R}/DCIM/{file}"), b"1", 1);
            dev.name_is_no_text(&format!("{R}/DCIM/{file}"), name);
        }
        let stats = try_backup(&dev, "DCIM").unwrap();
        assert_eq!(stats.warnings.len(), 2, "{stats:?}");
        assert!(
            stats.warnings[1].ends_with(" as DCIM/�A (2).jpg"),
            "{stats:?}"
        );
    }

    /// tar names it in two lines. It is a photo that is not in the backup, whatever its name.
    #[test]
    fn a_line_break_in_the_name_of_the_only_photo_hides_nothing() {
        for sdk in [30, 34] {
            let dev = FakeDevice::android(sdk);
            dev.put_file(&format!("{R}/DCIM/big.mp4"), &[1; 700], 1);
            dev.put_file(&format!("{R}/DCIM/b\nx.jpg"), &[1; 700], 1);
            dev.tar_cannot_open(&format!("{R}/DCIM/b\nx.jpg"));
            let top = TopFolder {
                name: "DCIM".into(),
                category: CategoryId::Photos,
                bytes: 0,
            };
            let tmp = tempfile::tempdir().unwrap();
            let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", top.category));
            let rules = ["*.mp4".to_string()];
            let skips = PhoneSkips::default();
            let result = backup(&dev, &top, &mut w, &rules, &skips, &mut |_| {});
            let error = result.unwrap_err().to_string();
            assert!(error.contains("x.jpg"), "{sdk}: {error}");
        }
    }

    /// Killed right after its last byte. Files that it could not read would not be named.
    #[test]
    fn a_whole_archive_from_a_tar_that_says_nothing_about_its_error_is_no_success() {
        let dev = with_files(&["Music/a.mp3"]);
        dev.end_next_backup_after(usize::MAX, 137);
        let error = try_backup(&dev, "Music").unwrap_err().to_string();
        assert!(error.contains("137"), "{error}");
    }

    #[test]
    fn a_name_that_is_no_text_is_stored_changed_and_named() {
        for sdk in [28, 34] {
            let dev = FakeDevice::android(sdk);
            for path in ["a.jpg", "b.jpg", "dir/c.jpg", "z.jpg", "out/d.jpg"] {
                dev.put_file(&format!("{R}/DCIM/{path}"), b"1234", 1);
            }
            dev.name_is_no_text(&format!("{R}/DCIM/b.jpg"), b"b\xe4\xff.jpg");
            dev.name_is_no_text(&format!("{R}/DCIM/dir"), b"d\xfcr");
            dev.name_is_no_text(&format!("{R}/DCIM/out/d.jpg"), b"\xfc");
            let tmp = tempfile::tempdir().unwrap();
            let mut w =
                PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", CategoryId::Photos));
            let top = TopFolder {
                name: "DCIM".into(),
                category: CategoryId::Photos,
                bytes: 0,
            };
            let out = ["DCIM/out".to_string()];
            let skips = PhoneSkips::default();
            let stats = backup(&dev, &top, &mut w, &out, &skips, &mut |_| {}).unwrap();
            assert_eq!(stats.files, 4, "{stats:?}");
            let expected = [
                "DCIM/b\\xe4\\xff.jpg: its name is not valid text, so a restore will write it as DCIM/b\u{fffd}\u{fffd}.jpg",
                "DCIM/d\\xfcr: its name is not valid text, so a restore will write it as DCIM/d\u{fffd}r",
            ];
            assert_eq!(stats.warnings, expected, "{sdk}");
            let parts = w.finish().unwrap();
            let mut ar = open_part(tmp.path(), &parts[0], None).unwrap();
            let names = ar.entries().unwrap().map(|e| {
                let e = e.unwrap();
                String::from_utf8(e.path_bytes().to_vec()).unwrap()
            });
            let names: Vec<String> = names.collect();
            for name in [
                "DCIM/b\u{fffd}\u{fffd}.jpg",
                "DCIM/d\u{fffd}r/c.jpg",
                "DCIM/z.jpg",
            ] {
                assert!(names.iter().any(|n| n == name), "{names:?}");
            }
        }
    }

    fn phone_with_a_photo_it_cannot_open(sdk: u32, name: &str) -> FakeDevice {
        let dev = FakeDevice::android(sdk);
        dev.put_file(&format!("{R}/DCIM/a.jpg"), &[1; 700], 1);
        dev.put_file(&format!("{R}/DCIM/{name}"), &[2; 1_024], 1);
        dev.put_file(&format!("{R}/DCIM/c.jpg"), &[3; 300], 1);
        dev.tar_cannot_open(&format!("{R}/DCIM/{name}"));
        dev
    }

    #[test]
    fn a_file_the_phone_cannot_open_is_left_out_and_named() {
        for (sdk, tars) in [(28, 2), (29, 2), (30, 1), (34, 1)] {
            let dev = phone_with_a_photo_it_cannot_open(sdk, "b [1].jpg");
            let tmp = tempfile::tempdir().unwrap();
            let top = TopFolder {
                name: "DCIM".into(),
                category: CategoryId::Photos,
                bytes: 0,
            };
            let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", top.category));
            let mut seen = 0;
            let stats = backup(&dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |n| {
                seen += n;
            })
            .unwrap();
            let parts = w.finish().unwrap();
            assert_eq!(parts.len(), 1, "{sdk}");
            let mut files = Vec::new();
            for e in open_part(tmp.path(), &parts[0], None)
                .unwrap()
                .entries()
                .unwrap()
            {
                let mut e = e.unwrap();
                let mut data = Vec::new();
                e.read_to_end(&mut data).unwrap();
                if e.header().entry_type().is_file() {
                    files.push((e.path().unwrap().to_string_lossy().to_string(), data));
                }
            }
            let whole = [("DCIM/a.jpg", vec![1; 700]), ("DCIM/c.jpg", vec![3; 300])];
            assert!(files == whole.map(|(p, d)| (p.to_string(), d)), "{sdk}");
            assert_eq!((stats.files, stats.bytes), (2, 1_000), "{sdk}");
            assert!((1_000..=2_024).contains(&seen), "not counted twice: {seen}");
            assert_eq!(stats.warnings.len(), 1, "{sdk}: {stats:?}");
            assert!(stats.warnings[0].contains("DCIM/b [1].jpg"), "{stats:?}");
            let ran = dev.log();
            let ran = ran.iter().filter(|c| c.starts_with("tar "));
            assert_eq!(ran.count(), tars, "{sdk}");
        }
    }

    /// tar's message has a line break in the middle of the name.
    #[test]
    fn a_name_that_cannot_be_read_from_tars_message_fails_the_folder() {
        for sdk in [28, 29] {
            let src = FakeDevice::android(sdk);
            for (name, size) in [
                ("a.txt", 10),
                ("b\nx.bin", 1_024),
                ("c.txt", 500),
                ("d", 10),
            ] {
                src.put_file(&format!("{R}/Download/{name}"), &vec![7; size], 1);
            }
            src.tar_cannot_open(&format!("{R}/Download/b\nx.bin"));
            let error = try_backup(&src, "Download").unwrap_err().to_string();
            assert!(error.contains("b"), "{sdk}: {error}");
        }
    }

    #[test]
    fn a_file_android_10_can_neither_open_nor_skip_fails_the_folder() {
        // No exact tar pattern exists for this name.
        let dev = phone_with_a_photo_it_cannot_open(29, "b*.jpg");
        let error = try_backup(&dev, "DCIM").unwrap_err().to_string();
        assert!(error.contains("DCIM/b*.jpg"), "{error}");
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
