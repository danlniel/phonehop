//! Photos & videos and Files & downloads: everything under /storage/emulated/0 except Android/.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use crate::device::cmd::Cmd;
use crate::device::parse::{parse_du_k, parse_ls, parse_stat_listing};
use crate::device::quote::sh_quote;
use crate::device::{CmdOutput, Device, STORAGE_ROOT};
use crate::format::part::{
    EntryKind, EntryMeta, PartSeriesWriter, append_entry, open_part, verify_checksum,
};
use crate::format::safe_path::{check_link_target, safe_rel_path};
use crate::format::{PartInfo, Password};
use crate::model::capability::CategoryId;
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

/// Excluded paths of one top folder that the phone's own tar leaves out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PhoneSkips {
    /// tar `--exclude` patterns, each matching exactly one path (and everything below it).
    patterns: Vec<String>,
    /// How many files that leaves out.
    files: u64,
}

/// True when the rules leave out `rel` and everything that is or could be below it.
/// `is_excluded` alone does not say that: `DCIM/?amera` matches a folder, not its files.
pub fn excludes_all_below(rel: &str, user: &[String]) -> bool {
    rel.split('/').any(|c| c == ".thumbnails")
        || user.iter().any(|g| {
            let g = g.trim_end_matches('/');
            g == rel
                || rel.starts_with(&format!("{g}/"))
                || (g.ends_with('*') && glob_match(g, rel))
        })
}

/// True when a rule like `DCIM/Camera/*` leaves out everything below `dir`, whatever its
/// name, but not `dir` itself.
fn excludes_all_inside(dir: &str, user: &[String]) -> bool {
    let inside = format!("{dir}/");
    user.iter()
        .any(|g| g.ends_with('*') && glob_match(g, &inside))
}

/// The tar pattern for exactly this path. None for names whose escaping no phone was
/// checked with; Android's shared storage allows none of them, apart from the line break.
fn tar_pattern(rel: &str) -> Option<String> {
    if rel.contains(['*', '?', '\\', '\n', char::REPLACEMENT_CHARACTER]) {
        return None;
    }
    Some(format!("./{}", rel.replace('[', "\\[").replace(']', "\\]")))
}

/// Room for `--exclude` patterns in one phone command. It is also an argument of adb on the
/// computer, and Windows takes 32,767 characters for a whole command line.
const MAX_PATTERN_BYTES: usize = 24_000;

/// Works out what the exclude rules leave of `top`: its size without the excluded files,
/// and the excluded paths the phone can skip itself. Our own rules decide, on the phone's
/// file list; the phone only gets exact paths. What does not fit or cannot be written as an
/// exact path is filtered on the computer, as everything is once more by `copy_entries`.
pub fn plan_excludes(
    dev: &dyn Device,
    top: &TopEntry,
    excludes: &[String],
) -> Result<(u64, PhoneSkips)> {
    if excludes.is_empty() {
        // The built-in rules alone save little: not worth listing every file.
        return Ok((top.bytes, PhoneSkips::default()));
    }
    let find = Cmd::new("find")
        .arg(format!("{STORAGE_ROOT}/{}", top.name))
        .args(["-type", "f", "-exec", "stat", "-c", "%s %Y %n", "{}", "+"]);
    let out = dev.run(&find)?;
    if out.code != 0 && out.stdout.is_empty() {
        return Ok((top.bytes, PhoneSkips::default()));
    }
    let prefix = format!("{STORAGE_ROOT}/");
    let mut kept = 0u64;
    // Excluded path, and whether only what is inside it goes -> (bytes, files) that saves.
    let mut left_out: HashMap<(String, bool), (u64, u64)> = HashMap::new();
    let mut folders: HashSet<String> = HashSet::new();
    for f in parse_stat_listing(&out.text()) {
        let Some(rel) = f.path.strip_prefix(&prefix) else {
            continue;
        };
        folders.extend(rel.match_indices('/').map(|(i, _)| rel[..i].to_string()));
        if !is_excluded(rel, excludes) {
            kept += f.size;
            continue;
        }
        let key = rel
            .match_indices('/')
            .map(|(i, _)| &rel[..i])
            .find_map(|dir| {
                if excludes_all_below(dir, excludes) {
                    Some((dir.to_string(), false))
                } else if excludes_all_inside(dir, excludes) {
                    Some((dir.to_string(), true))
                } else {
                    None
                }
            })
            .unwrap_or_else(|| (rel.to_string(), false));
        let saved = left_out.entry(key).or_default();
        saved.0 += f.size;
        saved.1 += 1;
    }
    // A line break in a name can make a folder look like a file, and a pattern takes along
    // everything below its path.
    left_out.retain(|(path, inside), _| {
        *inside || !folders.contains(path) || excludes_all_below(path, excludes)
    });
    let mut left_out: Vec<_> = left_out.into_iter().collect();
    left_out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut skips = PhoneSkips::default();
    let mut room = MAX_PATTERN_BYTES;
    for ((path, inside), (_, files)) in left_out {
        let Some(mut pattern) = tar_pattern(&path) else {
            continue;
        };
        if inside {
            pattern.push_str("/*");
        }
        let len = " --exclude ".len() + sh_quote(&pattern).len();
        if len > room {
            continue; // a shorter one may still fit
        }
        room -= len;
        skips.patterns.push(pattern);
        skips.files += files;
    }
    Ok((kept, skips))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SeriesStats {
    pub files: u64,
    pub bytes: u64,
    /// Files left out by the exclude rules, on the phone or here.
    pub excluded: u64,
    pub warnings: Vec<String>,
}

pub(crate) struct Counting<'a, R: Read> {
    pub(crate) inner: R,
    pub(crate) progress: &'a mut dyn FnMut(u64),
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
            if !e.header().entry_type().is_dir() {
                stats.excluded += 1;
            }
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
    let mut stream = dev.read_stream(&cmd)?;
    let mut received = 0;
    let counted = Counting {
        inner: &mut *stream,
        progress: &mut |n| received += n,
    };
    let copied = copy_entries(counted, writer, excludes, progress);
    let finished = stream.finish();
    match (copied, finished) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
        (Ok(stats), Ok(out)) => Ok((stats, out, received)),
    }
}

pub fn existing_files(dev: &dyn Device, tops: &[String]) -> Result<HashMap<String, (u64, u64)>> {
    let mut out = HashMap::new();
    let prefix = format!("{STORAGE_ROOT}/");
    for top in tops {
        let cmd = Cmd::new("find")
            .arg(format!("{STORAGE_ROOT}/{top}"))
            .args(["-type", "f", "-exec", "stat", "-c", "%s %Y %n", "{}", "+"]);
        let o = dev.run(&cmd)?;
        if o.code != 0 && o.stdout.is_empty() {
            if o.stderr.contains("No such file or directory") {
                continue; // folder does not exist on this phone
            }
            // Anything else (timeout, permission): an empty list would let the restore
            // overwrite files the phone already has.
            return Err(Error::Command {
                cmd: cmd.render(),
                code: o.code,
                stderr: o.stderr,
            });
        }
        for s in parse_stat_listing(&o.text()) {
            if let Some(rel) = s.path.strip_prefix(&prefix) {
                out.insert(rel.to_string(), (s.size, s.mtime));
            }
        }
    }
    Ok(out)
}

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

#[allow(clippy::too_many_arguments)]
fn send_parts<W: std::io::Write>(
    out: W,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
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
    for part in parts {
        let top = series_top(&part.series)?;
        let mut ar = open_part(root, part, password)?;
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
#[allow(clippy::too_many_arguments)]
pub fn restore_series(
    dev: &dyn Device,
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    rules: &RestoreRules,
    stats: &mut RestoreStats,
    progress: &mut dyn FnMut(u64),
    log: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<()> {
    for p in parts {
        verify_checksum(root, p)?;
    }
    let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", STORAGE_ROOT]);
    let mut sink = dev.write_stream(&cmd)?;
    let sent = send_parts(
        &mut *sink, root, parts, password, rules, stats, progress, log,
    );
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

/// `file://` URI for the media scanner, which decodes the path: escape what a URI parser
/// would read as an escape (`%`), a query (`?`) or a fragment (`#`).
fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for c in path.chars() {
        match c {
            '%' => uri.push_str("%25"),
            '#' => uri.push_str("%23"),
            '?' => uri.push_str("%3F"),
            c => uri.push(c),
        }
    }
    uri
}

pub fn rescan(dev: &dyn Device, restored: &[String]) -> Result<()> {
    if dev.info().sdk >= 29 {
        let cmd = Cmd::new("content").args([
            "call",
            "--uri",
            "content://media",
            "--method",
            "scan_volume",
            "--arg",
            "external_primary",
        ]);
        let out = dev.run(&cmd)?;
        // `content` prints a Java exception (to stderr) and still exits 0 when the call is
        // unsupported; check both streams.
        let threw = out.text().contains("Exception") || out.stderr.contains("Exception");
        if out.code == 0 && !threw {
            return Ok(());
        }
    }
    for chunk in restored.chunks(100) {
        let script = chunk
            .iter()
            .map(|rel| {
                Cmd::new("am")
                    .args([
                        "broadcast",
                        "-a",
                        "android.intent.action.MEDIA_SCANNER_SCAN_FILE",
                        "-d",
                    ])
                    .arg(file_uri(&format!("{STORAGE_ROOT}/{rel}")))
                    .render()
            })
            .collect::<Vec<_>>()
            .join(" >/dev/null; ");
        let cmd = Cmd::new("sh").arg("-c").arg(script);
        dev.run(&cmd)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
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

    /// Backs up one top folder the way a job does; returns its stats, the paths of the files
    /// in the backup, the planned size and the tar commands sent to the phone.
    fn back_up(
        dev: &FakeDevice,
        top: &str,
        excludes: &[&str],
    ) -> (SeriesStats, Vec<String>, u64, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let excludes: Vec<String> = excludes.iter().map(|s| s.to_string()).collect();
        let top = TopEntry {
            name: top.into(),
            category: CategoryId::Files,
            bytes: 999,
        };
        let (bytes, skips) = plan_excludes(dev, &top, &excludes).unwrap();
        let mut w = PartSeriesWriter::new(PartSpec {
            root: tmp.path().into(),
            series: format!("media/{}", top.name),
            category: CategoryId::Files,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        });
        let stats = backup_series(dev, &top, &mut w, &excludes, &skips, &mut |_| {}).unwrap();
        let mut files = Vec::new();
        for p in w.finish().unwrap() {
            let mut ar = open_part(tmp.path(), &p, None).unwrap();
            for e in ar.entries().unwrap() {
                let e = e.unwrap();
                if e.header().entry_type().is_file() {
                    files.push(e.path().unwrap().to_string_lossy().to_string());
                }
            }
        }
        files.sort();
        let tars = dev
            .log()
            .into_iter()
            .filter(|c| c.starts_with("tar "))
            .collect();
        (stats, files, bytes, tars)
    }

    fn with_files(paths: &[&str]) -> FakeDevice {
        let d = FakeDevice::android(34);
        for p in paths {
            d.put_file(&format!("{R}/{p}"), b"12345", 1);
        }
        d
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
    fn the_phone_never_skips_more_than_the_rules_say() {
        // `?amera` matches the folder but none of its files: they stay in the backup.
        let d = with_files(&["DCIM/Camera/a.jpg", "DCIM/Camera/b.txt"]);
        let (_, files, bytes, _) = back_up(&d, "DCIM", &["DCIM/?amera"]);
        assert_eq!((files.len(), bytes), (2, 10));

        // The same for a folder that is only named like a trashed file.
        let d = with_files(&["DCIM/.trashed-1-x/a.jpg", "DCIM/b/c.jpg"]);
        let (_, files, _, _) = back_up(&d, "DCIM", &["DCIM/b"]);
        assert_eq!(files, ["DCIM/.trashed-1-x/a.jpg"]);

        // Brackets are a wildcard for the phone's tar unless escaped.
        let d = with_files(&["Music/B [xy]/1", "Music/B x/1", "Music/B [xy] 2/1"]);
        let (_, files, _, tars) = back_up(&d, "Music", &["Music/B [xy]"]);
        assert_eq!(files, ["Music/B [xy] 2/1", "Music/B x/1"]);
        assert!(tars[0].contains(r"./Music/B \[xy\]"), "{tars:?}");
    }

    #[test]
    fn names_tar_could_misread_are_filtered_on_the_computer_only() {
        let odd = ["a*b", "a?b", r"a\b", "a\nb"];
        for name in odd {
            if cfg!(windows) && name.contains('\\') {
                continue; // there the fake phone's tar writer turns `\` into `/`
            }
            let d = with_files(&[&format!("Music/{name}/1"), "Music/other/1"]);
            let (stats, files, bytes, tars) = back_up(&d, "Music", &[&format!("Music/{name}/1")]);
            assert_eq!(files, ["Music/other/1"], "{name}");
            assert!((stats.files, stats.excluded, bytes) == (1, 1, 5), "{name}");
            assert!(!tars[0].contains("--exclude"), "{tars:?}");
        }
        let d = with_files(&["Music/it's \"q\"/1", "Music/it/1"]);
        let (_, files, _, tars) = back_up(&d, "Music", &["Music/it's \"q\""]);
        assert_eq!(files, ["Music/it/1"]);
        assert!(tars[0].contains("--exclude"), "{tars:?}");
    }

    #[test]
    fn wildcard_rules_become_exact_paths() {
        let d = with_files(&[
            "Download/a.iso",
            "Download/b/c.iso",
            "Download/big/x",
            "Download/k",
        ]);
        let (stats, files, bytes, tars) = back_up(&d, "Download", &["*.iso", "Download/bi*"]);
        assert_eq!(files, ["Download/k"]);
        assert_eq!((stats.excluded, bytes), (3, 5));
        for p in ["./Download/a.iso", "./Download/b/c.iso", "./Download/big "] {
            assert!(tars[0].contains(&format!("--exclude {p}")), "{p}: {tars:?}");
        }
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
    fn many_excluded_files_stay_within_one_command_line() {
        let names: Vec<String> = (0..4000)
            .map(|i| format!("Download/a rather long file name number {i:05}.iso"))
            .collect();
        let d = with_files(&names.iter().map(String::as_str).collect::<Vec<_>>());
        d.put_file(&format!("{R}/Download/huge.iso"), &[1; 5000], 1);
        d.put_file(&format!("{R}/Download/keep"), b"k", 1);
        let (stats, files, bytes, tars) = back_up(&d, "Download", &["*.iso"]);
        assert_eq!(files, ["Download/keep"]);
        assert_eq!((stats.excluded, bytes), (4001, 1));
        assert!(tars[0].len() < 30_000, "{}", tars[0].len());
        assert!(
            tars[0].contains("./Download/huge.iso"),
            "the biggest go first"
        );
    }

    #[test]
    fn a_rule_for_all_inside_a_folder_needs_one_pattern() {
        let d = with_files(&["DCIM/Camera/a.jpg", "DCIM/Camera/s/b.jpg", "DCIM/k.jpg"]);
        let (stats, files, bytes, tars) = back_up(&d, "DCIM", &["DCIM/Camera/*"]);
        assert_eq!(files, ["DCIM/k.jpg"]);
        assert_eq!((stats.excluded, bytes), (2, 5));
        assert_eq!(tars[0].matches("--exclude").count(), 1, "{tars:?}");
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

    use crate::format::PartInfo;
    use crate::format::part::PartSeriesWriter as Writer;
    use std::collections::HashMap;
    use std::path::Path;

    fn backup_of(dev: &FakeDevice, root: &Path, name: &str) -> Vec<PartInfo> {
        let spec = PartSpec {
            root: root.into(),
            series: format!("media/{name}"),
            category: CategoryId::Photos,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        };
        let mut w = Writer::new(spec);
        let top = TopEntry {
            name: name.into(),
            category: CategoryId::Photos,
            bytes: 0,
        };
        backup_series(dev, &top, &mut w, &[], &PhoneSkips::default(), &mut |_| {}).unwrap();
        w.finish().unwrap()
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
            root,
            parts,
            pw,
            &rules,
            &mut s,
            &mut |_| {},
            &mut |_| Ok(()),
        )
        .map(|()| s)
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
            tmp.path(),
            &parts,
            None,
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
    fn a_failed_listing_is_an_error_not_an_empty_folder() {
        let target = FakeDevice::android(34);
        target.put_file(&format!("{R}/DCIM/Camera/mine.jpg"), b"mine", 1);
        // What AdbDevice::run returns when `find` outlives its timeout.
        target.fail_next_run(-1, "timed out");
        assert!(existing_files(&target, &["DCIM".into()]).is_err());
    }

    /// A hand-made part for `series` holding one file entry at `path`.
    fn crafted_part(root: &Path, series: &str, path: &str) -> Vec<PartInfo> {
        let spec = PartSpec {
            root: root.into(),
            series: series.into(),
            category: CategoryId::Files,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        };
        let mut w = Writer::new(spec);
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
    fn restore_skips_links_and_keeps_the_phone_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = Writer::new(PartSpec {
            root: tmp.path().into(),
            series: "media/DCIM".into(),
            category: CategoryId::Photos,
            level: 3,
            split_bytes: DEFAULT_SPLIT_BYTES,
            password: None,
            work_factor: None,
        });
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

    #[test]
    fn rescan_command_depends_on_android_version() {
        let new = FakeDevice::android(34);
        rescan(&new, &["DCIM/a.jpg".into()]).unwrap();
        assert!(
            new.log().contains(
                &"content call --uri content://media --method scan_volume --arg external_primary"
                    .to_string()
            )
        );
        assert!(
            new.log().iter().all(|c| !c.starts_with("sh -c")),
            "no fallback when scan_volume works"
        );

        let mid = FakeDevice::android(30);
        rescan(&mid, &["DCIM/a.jpg".into()]).unwrap();
        assert!(
            mid.log().iter().any(|c| c.starts_with("content call")),
            "tries scan_volume first"
        );
        assert!(
            mid.log().iter().any(|c| c.starts_with("sh -c")),
            "falls back after an Exception"
        );

        let old = FakeDevice::android(28);
        let files: Vec<String> = (0..150).map(|i| format!("DCIM/{i}.jpg")).collect();
        rescan(&old, &files).unwrap();
        assert!(
            old.log().iter().all(|c| !c.starts_with("content call")),
            "API 28 skips scan_volume"
        );
        let batches: Vec<String> = old
            .log()
            .into_iter()
            .filter(|c| c.starts_with("sh -c"))
            .collect();
        assert_eq!(batches.len(), 2);
        assert!(batches[0].contains("MEDIA_SCANNER_SCAN_FILE"));
        assert!(batches[0].contains("file:///storage/emulated/0/DCIM/0.jpg"));

        // In a URI, `#` starts a fragment, `?` a query and `%` an escape: encode them.
        let odd = FakeDevice::android(28);
        rescan(&odd, &["DCIM/a#1 100%?.jpg".into()]).unwrap();
        assert!(
            odd.log()
                .iter()
                .any(|c| c.contains("file:///storage/emulated/0/DCIM/a%231 100%25%3F.jpg")),
            "{:?}",
            odd.log()
        );
    }
}
