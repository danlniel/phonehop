//! Sends photos and files from the backup to the phone.

use std::collections::HashMap;

use crate::counting_reader::Counting;
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};
use crate::format::part_reader::SeriesReader;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta, append_entry};
use crate::model::category::classify;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    KeepPhone,
    Overwrite,
}

/// How a restore treats the phone: what it already has, and what to do about it.
#[derive(Debug, Clone, Copy)]
pub struct RestoreRules<'a> {
    /// Files on the phone before the job (rel path → size, mtime).
    pub existing: &'a HashMap<String, (u64, u64)>,
    pub conflict: Conflict,
    /// Bytes the files may take on the phone, each rounded up to 4 KiB. Before a file would
    /// go past it, the stream ends at that file's boundary and nothing more is sent.
    pub budget: u64,
    /// Lower-case paths an interrupted earlier restore of this backup was writing: they are
    /// phonehop's own, so a different version on the phone is replaced, not kept.
    pub replace: &'a std::collections::HashSet<String>,
}

const BLOCK: u64 = 4096;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreStats {
    pub files: u64,
    pub bytes: u64,
    pub identical: u64,
    pub conflicts: u64,
    pub restored: Vec<String>,
    pub warnings: Vec<String>,
    /// Space the sent files take, counted against the budget.
    pub charged: u64,
    /// The budget ran out: `not_restored` files were not sent.
    pub full: bool,
    pub not_restored: u64,
    /// The file being sent when the stream broke: it may be cut short on the phone.
    pub in_flight: Option<String>,
}

/// The top-level folder a media series restores into: one plain name, never `Android`.
fn series_top(series: &str) -> Result<&str> {
    series
        .strip_prefix("media/")
        .filter(|t| !t.is_empty() && !t.contains(['/', '\0']) && classify(t).is_some())
        .ok_or_else(|| Error::UnsafePath(series.to_string()))
}

fn send_parts<W: std::io::Write>(
    out: W,
    series: SeriesReader,
    rules: &RestoreRules,
    stats: &mut RestoreStats,
    progress: &mut dyn FnMut(u64),
    log: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<()> {
    // Shared storage ignores case: Report.pdf on the phone is the same file as report.pdf.
    let existing: HashMap<String, (u64, u64)> = rules
        .existing
        .iter()
        .map(|(k, v)| (k.to_lowercase(), *v))
        .collect();
    let mut b = tar::Builder::new(out);
    for part in series.parts() {
        let top = series_top(&part.series)?;
        let mut ar = series.open(part)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            let rel = safe_rel_path(&e.path()?.to_string_lossy())?;
            // Only `existing` (the series' own folder) guards against overwriting, and
            // Android/ is never restored: an entry anywhere else is refused.
            if rel != top && !rel.starts_with(&format!("{top}/")) {
                return Err(Error::UnsafePath(rel));
            }
            let mtime = e.header().mtime().unwrap_or(0);
            let mode = e.header().mode().unwrap_or(0o660);
            // Shared storage holds only folders and files. tar -x would first remove what the
            // phone has at a link's path, so links and special entries are never sent.
            let kind = match e.header().entry_type() {
                tar::EntryType::Directory => EntryKind::Dir,
                tar::EntryType::Regular | tar::EntryType::Continuous => {
                    EntryKind::File { size: e.size() }
                }
                other => {
                    stats
                        .warnings
                        .push(format!("skipped {rel}: {other:?} entries are not restored"));
                    continue;
                }
            };
            if let EntryKind::File { size } = kind {
                let lower = rel.to_lowercase();
                if let Some(&(have_size, have_mtime)) = existing.get(&lower) {
                    if have_size == size && have_mtime == mtime {
                        stats.identical += 1;
                        continue;
                    }
                    if rules.conflict == Conflict::KeepPhone && !rules.replace.contains(&lower) {
                        stats.conflicts += 1;
                        // A file an interrupted restore cut short looks like this, too.
                        stats.warnings.push(format!(
                            "kept the phone's own {rel} ({have_size} bytes; the backup's is {size} bytes)"
                        ));
                        continue;
                    }
                }
                let cost = size.div_ceil(BLOCK) * BLOCK;
                if stats.full || stats.charged + cost > rules.budget {
                    stats.full = true;
                    stats.not_restored += 1;
                    continue;
                }
                stats.charged += cost;
                stats.files += 1;
                stats.bytes += size;
                stats.restored.push(rel.clone());
            }
            if stats.full {
                continue; // no folders either once the phone is full
            }
            let is_file = matches!(kind, EntryKind::File { .. });
            if is_file {
                log(&rel)?;
                stats.in_flight = Some(rel.clone());
            }
            let meta = EntryMeta {
                path: rel,
                mtime,
                mode,
                kind,
            };
            let mut counted = Counting {
                inner: &mut e,
                progress: &mut *progress,
            };
            append_entry(&mut b, &meta, &mut counted)?;
            if is_file {
                stats.in_flight = None;
            }
        }
    }
    b.finish()?;
    Ok(())
}

/// Streams one series into the phone's `tar -x`. `stats` is filled as it goes, so it also
/// says what was sent when the series fails.
pub fn restore_series(
    dev: &dyn Device,
    series: SeriesReader,
    rules: &RestoreRules,
    stats: &mut RestoreStats,
    progress: &mut dyn FnMut(u64),
    log: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<()> {
    series.verify()?;
    let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", STORAGE_ROOT]);
    let mut sink = dev.write_stream(&cmd)?;
    let sent = send_parts(&mut *sink, series, rules, stats, progress, log);
    let finished = sink.finish();
    match (sent, finished) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        // tar's own words (like a full disk), not our broken pipe.
        (sent, Ok(out))
            if out.code != 0 && sent.as_ref().err().is_none_or(Error::is_broken_pipe) =>
        {
            Err(Error::Command {
                cmd: cmd.render(),
                code: out.code,
                stderr: out.stderr,
            })
        }
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
        (Ok(()), Ok(_)) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::shared_storage::existing_files;
    use crate::category::shared_storage::tests::{R, backup_of, phone};
    use crate::fake_phone::FakeDevice;
    use crate::format::part_writer::PartSeriesWriter;
    use crate::format::{PartInfo, Password};
    use crate::model::category::CategoryId;
    use crate::test_support::part_spec;
    use std::path::Path;

    fn restore(
        dev: &FakeDevice,
        root: &Path,
        parts: &[PartInfo],
        pw: Option<&Password>,
        existing: &HashMap<String, (u64, u64)>,
        conflict: Conflict,
    ) -> Result<RestoreStats> {
        let none = std::collections::HashSet::new();
        let rules = RestoreRules {
            existing,
            conflict,
            budget: u64::MAX,
            replace: &none,
        };
        let mut s = RestoreStats::default();
        restore_series(
            dev,
            SeriesReader::new(root, parts, pw),
            &rules,
            &mut s,
            &mut |_| {},
            &mut |_| Ok(()),
        )
        .map(|()| s)
    }

    /// A hand-made part for `series` holding one file entry at `path`.
    fn crafted_part(root: &Path, series: &str, path: &str) -> Vec<PartInfo> {
        let spec = part_spec(root, series, CategoryId::Files);
        let mut w = PartSeriesWriter::new(spec);
        let meta = EntryMeta {
            path: path.into(),
            mtime: 1,
            mode: 0o660,
            kind: EntryKind::File { size: 4 },
        };
        w.append(&meta, &mut &b"evil"[..]).unwrap();
        w.finish().unwrap()
    }

    #[test]
    fn a_tar_that_gives_up_midway_is_quoted() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        target.cut_next_restore_after(600);
        target.fail_next_restore_exit(1);
        let err = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &HashMap::new(),
            Conflict::KeepPhone,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("tar: write error"), "{err}");
    }

    #[test]
    fn files_the_journal_names_are_replaced_and_every_sent_file_is_logged() {
        let tmp = tempfile::tempdir().unwrap();
        let src = phone();
        let parts = backup_of(&src, tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jp", 1_900_000_000);
        let existing = existing_files(&target, &["DCIM".into()]).unwrap();
        let replace: std::collections::HashSet<String> =
            ["dcim/camera/a.jpg".to_string()].into_iter().collect();
        let rules = RestoreRules {
            existing: &existing,
            conflict: Conflict::KeepPhone,
            budget: u64::MAX,
            replace: &replace,
        };
        let mut s = RestoreStats::default();
        let mut logged = Vec::new();
        restore_series(
            &target,
            SeriesReader::new(tmp.path(), &parts, None),
            &rules,
            &mut s,
            &mut |_| {},
            &mut |p| {
                logged.push(p.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/a.jpg")).unwrap().0,
            b"jpeg-a"
        );
        assert_eq!(logged, vec!["DCIM/Camera/a.jpg".to_string()]);
        assert_eq!(s.conflicts, 0);
    }

    #[test]
    fn restore_round_trip_keeps_content_and_dates() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let target = FakeDevice::android(34);
        let existing = existing_files(&target, &["DCIM".into()]).unwrap();
        assert!(existing.is_empty());
        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (1, 0, 0));
        assert_eq!(s.restored, vec!["DCIM/Camera/a.jpg".to_string()]);
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/a.jpg")),
            Some((b"jpeg-a".to_vec(), 1_600_000_000))
        );
    }

    #[test]
    fn restore_skips_links_and_keeps_the_phone_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "media/DCIM", CategoryId::Photos));
        let link = EntryMeta {
            path: "DCIM/a.jpg".into(),
            mtime: 1,
            mode: 0o777,
            kind: EntryKind::Symlink {
                target: "b.jpg".into(),
            },
        };
        w.append(&link, &mut std::io::empty()).unwrap();
        let parts = w.finish().unwrap();
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/a.jpg"), b"mine", 1);
        let existing = existing_files(&target, &["DCIM".into()]).unwrap();
        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!(target.file(&format!("{R}/DCIM/a.jpg")).unwrap().0, b"mine");
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    }

    #[test]
    fn restore_writes_only_inside_the_series_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/Download/doc.pdf"), b"mine", 1);
        for (series, path) in [
            ("media/DCIM", "Download/doc.pdf"),
            ("media/DCIM", "DCIMx/a.jpg"),
            ("media/Android", "Android/data/com.x/f"),
        ] {
            let dir = tmp.path().join(path.replace('/', "_"));
            let parts = crafted_part(&dir, series, path);
            let existing = existing_files(&target, &["DCIM".into()]).unwrap();
            let r = restore(&target, &dir, &parts, None, &existing, Conflict::KeepPhone);
            assert!(
                matches!(r, Err(Error::UnsafePath(_))),
                "{series} {path}: {r:?}"
            );
        }
        assert_eq!(
            target.file(&format!("{R}/Download/doc.pdf")).unwrap().0,
            b"mine"
        );
        assert!(!target.exists(&format!("{R}/DCIMx/a.jpg")));
        assert!(!target.exists(&format!("{R}/Android/data/com.x/f")));
    }

    #[test]
    fn a_name_differing_only_in_case_counts_as_already_there() {
        // Shared storage is case-insensitive: writing report.pdf would replace Report.pdf.
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(34);
        src.put_file(&format!("{R}/Download/report.pdf"), b"from-backup", 5);
        let parts = backup_of(&src, tmp.path(), "Download");
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/Download/Report.pdf"), b"phone-own", 9);
        let existing = existing_files(&target, &["Download".into()]).unwrap();
        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.conflicts), (0, 1));
        assert!(!target.exists(&format!("{R}/Download/report.pdf")));
    }

    #[test]
    fn existing_files_are_skipped_or_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let src = phone();
        src.put_file(&format!("{R}/DCIM/Camera/same.jpg"), b"same", 5);
        src.put_file(&format!("{R}/DCIM/Camera/diff.jpg"), b"from-backup", 5);
        let parts = backup_of(&src, tmp.path(), "DCIM");

        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/Camera/same.jpg"), b"same", 5);
        target.put_file(&format!("{R}/DCIM/Camera/diff.jpg"), b"phone-own", 9);
        let existing = existing_files(&target, &["DCIM".into(), "Missing".into()]).unwrap();
        assert_eq!(existing.get("DCIM/Camera/same.jpg"), Some(&(4, 5)));

        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::KeepPhone,
        )
        .unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (1, 1, 1));
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/diff.jpg")).unwrap().0,
            b"phone-own"
        );

        let s = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &existing,
            Conflict::Overwrite,
        )
        .unwrap();
        assert_eq!((s.files, s.identical, s.conflicts), (2, 1, 0));
        assert_eq!(
            target.file(&format!("{R}/DCIM/Camera/diff.jpg")).unwrap().0,
            b"from-backup"
        );
    }

    #[test]
    fn damaged_part_is_refused_before_touching_the_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backup_of(&phone(), tmp.path(), "DCIM");
        let p = tmp.path().join(&parts[0].path);
        let mut b = std::fs::read(&p).unwrap();
        b[10] ^= 1;
        std::fs::write(&p, b).unwrap();
        let target = FakeDevice::android(34);
        let r = restore(
            &target,
            tmp.path(),
            &parts,
            None,
            &HashMap::new(),
            Conflict::KeepPhone,
        );
        assert!(matches!(r, Err(Error::Checksum(_))));
        assert!(target.log().iter().all(|c| !c.starts_with("tar -x")));
    }
}
