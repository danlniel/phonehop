//! Photos & videos and Files & downloads: everything under /storage/emulated/0 except Android/.

use std::io::Read;

use crate::capability::CategoryId;
use crate::cmd::Cmd;
use crate::device::parse::{parse_du_k, parse_ls};
use crate::device::{Device, STORAGE_ROOT};
use crate::format::part::{EntryKind, EntryMeta, PartSeriesWriter};
use crate::format::safety::{check_link_target, safe_rel_path};
use crate::{Error, Result};

pub const PHOTO_DIRS: [&str; 3] = ["DCIM", "Pictures", "Movies"];

pub fn classify(name: &str) -> Option<CategoryId> {
    match name {
        "." | ".." | "Android" => None,
        n if PHOTO_DIRS.contains(&n) => Some(CategoryId::Photos),
        _ => Some(CategoryId::Files),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopEntry {
    pub name: String,
    pub category: CategoryId,
    pub bytes: u64,
}

pub fn scan(dev: &dyn Device) -> Result<Vec<TopEntry>> {
    let ls = Cmd::new("ls").args(["-1a", STORAGE_ROOT]);
    let names = parse_ls(&dev.run(&ls)?.check(&ls)?.text());
    let tops: Vec<(String, CategoryId)> = names
        .into_iter()
        .filter_map(|n| classify(&n).map(|c| (n, c)))
        .collect();
    if tops.is_empty() {
        return Ok(Vec::new());
    }
    let du = Cmd::new("du")
        .args(["-s", "-k"])
        .args(tops.iter().map(|(n, _)| format!("{STORAGE_ROOT}/{n}")));
    // du exits non-zero when a subfolder is unreadable but still prints totals.
    let sizes = parse_du_k(&dev.run(&du)?.text());
    Ok(tops
        .into_iter()
        .map(|(name, category)| {
            let path = format!("{STORAGE_ROOT}/{name}");
            let kb = sizes
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, k)| *k)
                .unwrap_or(0);
            TopEntry {
                name,
                category,
                bytes: kb * 1024,
            }
        })
        .collect())
}

/// `*` matches any run of characters (including `/`), `?` matches one character.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn default_excluded(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    rel.split('/').any(|c| c == ".thumbnails")
        || name.starts_with(".trashed-")
        || name.starts_with(".pending-")
}

pub fn is_excluded(rel: &str, user: &[String]) -> bool {
    default_excluded(rel)
        || user.iter().any(|g| {
            let g = g.trim_end_matches('/');
            glob_match(g, rel) || rel.starts_with(&format!("{g}/"))
        })
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SeriesStats {
    pub files: u64,
    pub bytes: u64,
    pub excluded: u64,
    pub warnings: Vec<String>,
}

struct Counting<'a, R: Read> {
    inner: R,
    progress: &'a mut dyn FnMut(u64),
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            (self.progress)(n as u64);
        }
        Ok(n)
    }
}

fn copy_entries<R: Read>(
    src: R,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    progress: &mut dyn FnMut(u64),
) -> Result<SeriesStats> {
    let mut stats = SeriesStats::default();
    let mut ar = tar::Archive::new(src);
    for entry in ar.entries()? {
        let mut e = entry?;
        let raw = e.path()?.to_string_lossy().to_string();
        let rel = match safe_rel_path(&raw) {
            Ok(r) => r,
            Err(_) => {
                stats
                    .warnings
                    .push(format!("skipped unsafe path from phone: {raw}"));
                continue;
            }
        };
        if is_excluded(&rel, excludes) {
            stats.excluded += 1;
            continue;
        }
        let mtime = e.header().mtime().unwrap_or(0);
        let mode = e.header().mode().unwrap_or(0o660);
        let kind = match e.header().entry_type() {
            tar::EntryType::Directory => EntryKind::Dir,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                EntryKind::File { size: e.size() }
            }
            tar::EntryType::Symlink => {
                let target = e
                    .link_name()?
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                if check_link_target(&rel, &target).is_err() {
                    stats
                        .warnings
                        .push(format!("skipped link pointing outside: {rel} -> {target}"));
                    continue;
                }
                EntryKind::Symlink { target }
            }
            other => {
                stats
                    .warnings
                    .push(format!("skipped special file {rel} ({other:?})"));
                continue;
            }
        };
        let is_file = matches!(kind, EntryKind::File { .. });
        let size = if let EntryKind::File { size } = kind {
            size
        } else {
            0
        };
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
        writer.append(&meta, &mut counted)?;
        if is_file {
            stats.files += 1;
            stats.bytes += size;
        }
    }
    Ok(stats)
}

pub fn backup_series(
    dev: &dyn Device,
    top: &TopEntry,
    writer: &mut PartSeriesWriter,
    excludes: &[String],
    progress: &mut dyn FnMut(u64),
) -> Result<SeriesStats> {
    let cmd = Cmd::new("tar").args(["-c", "-f", "-", "-C", STORAGE_ROOT, top.name.as_str()]);
    let mut stream = dev.read_stream(&cmd)?;
    let copied = copy_entries(&mut *stream, writer, excludes, progress);
    let finished = stream.finish();
    match (copied, finished) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
        (Ok(mut stats), Ok(out)) => {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::FakeDevice;
    use crate::format::part::{DEFAULT_SPLIT_BYTES, PartSpec, open_part};
    use std::io::Read;

    const R: &str = STORAGE_ROOT;

    fn phone() -> FakeDevice {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/Camera/a.jpg"), b"jpeg-a", 1_600_000_000);
        d.put_file(&format!("{R}/DCIM/.thumbnails/t.jpg"), b"t", 1);
        d.put_file(&format!("{R}/DCIM/x/.trashed-1700000000-b.jpg"), b"b", 1);
        d.put_file(
            &format!("{R}/Download/doc.pdf"),
            &[7u8; 3000],
            1_600_000_001,
        );
        d.put_file(&format!("{R}/notes.txt"), b"n", 1);
        d.put_file(&format!("{R}/Android/data/com.x/f"), b"f", 1);
        d
    }

    #[test]
    fn classify_top_level() {
        assert_eq!(classify("DCIM"), Some(CategoryId::Photos));
        assert_eq!(classify("Movies"), Some(CategoryId::Photos));
        assert_eq!(classify("Download"), Some(CategoryId::Files));
        assert_eq!(classify("Android"), None);
        assert_eq!(classify(".."), None);
    }

    #[test]
    fn globs_and_excludes() {
        assert!(glob_match("*.tmp", "Download/a.tmp"));
        assert!(glob_match("DCIM/?amera", "DCIM/Camera"));
        assert!(!glob_match("*.tmp", "Download/a.tmpx"));
        assert!(default_excluded("DCIM/.thumbnails"));
        assert!(default_excluded("DCIM/.thumbnails/t.jpg"));
        assert!(default_excluded("DCIM/x/.trashed-1-b.jpg"));
        assert!(default_excluded("Pictures/.pending-1-c.jpg"));
        assert!(!default_excluded("DCIM/Camera/a.jpg"));
        assert!(is_excluded("Download/big/x.iso", &["Download/big".into()]));
        assert!(!is_excluded("Download/bigger/x", &["Download/big".into()]));
    }

    #[test]
    fn scan_lists_top_folders_with_sizes() {
        let tops = scan(&phone()).unwrap();
        let names: Vec<(&str, CategoryId, u64)> = tops
            .iter()
            .map(|t| (t.name.as_str(), t.category, t.bytes))
            .collect();
        assert_eq!(
            names,
            vec![
                ("DCIM", CategoryId::Photos, 1024),
                ("Download", CategoryId::Files, 3 * 1024),
                ("notes.txt", CategoryId::Files, 1024),
            ]
        );
    }

    #[test]
    fn backs_up_a_folder_skipping_excluded_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = phone();
        let top = TopEntry {
            name: "DCIM".into(),
            category: CategoryId::Photos,
            bytes: 0,
        };
        let spec = PartSpec {
            root: tmp.path().into(),
            series: "media/DCIM".into(),
            category: CategoryId::Photos,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        };
        let mut w = PartSeriesWriter::new(spec);
        let mut seen = 0u64;
        let stats = backup_series(&dev, &top, &mut w, &[], &mut |n| seen += n).unwrap();
        let parts = w.finish().unwrap();
        assert_eq!((stats.files, stats.bytes, stats.excluded), (1, 6, 3));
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
    fn missing_folder_is_a_warning_and_disconnect_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = phone();
        let spec = |s: &str| PartSpec {
            root: tmp.path().into(),
            series: s.into(),
            category: CategoryId::Files,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        };
        let gone = TopEntry {
            name: "Nope".into(),
            category: CategoryId::Files,
            bytes: 0,
        };
        let mut w = PartSeriesWriter::new(spec("media/Nope"));
        let stats = backup_series(&dev, &gone, &mut w, &[], &mut |_| {}).unwrap();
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
            backup_series(&dev, &top, &mut w, &[], &mut |_| {}),
            Err(Error::DeviceGone(_))
        ));
        w.abort();
    }
}
