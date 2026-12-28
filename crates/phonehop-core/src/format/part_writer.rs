use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;

use super::crypto::{Password, encrypt_writer};
use super::manifest::PartInfo;
use crate::atomic_file::{self, AtomicFile, partial_path};
use crate::checksum::HashWriter;
use crate::format::SeriesKind;
use crate::format::tar_entry::{EntryKind, EntryMeta, append_entry};
use crate::model::category::CategoryId;
use crate::model::source::Source;
use crate::stop::StopFlag;
use crate::{Error, Result, private};

pub const DEFAULT_SPLIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The most tar data a part takes, unless a single file has more: a little less than twice
/// the split size. With the default that is below 4 GiB, the largest file a FAT32 drive
/// holds; the rest of it is for what zstd and age add.
fn most_bytes(split_bytes: u64) -> u64 {
    split_bytes.saturating_mul(2) - split_bytes / 64
}

/// What an entry takes in the tar: its header, and its content in whole blocks.
fn tar_bytes(content: u64) -> u64 {
    content.div_ceil(512).saturating_add(1).saturating_mul(512)
}

/// Series names keep the phone's real folder name; file names must also be valid on Windows.
pub fn windows_safe_name(series: &str) -> String {
    let mut s: String = series
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
        s.push('_');
    }
    s
}

/// What the file names of a series start with; the `n`-th choice, for when others are taken.
/// Different folder names can map to one file name ("Notes " and "Notes_"), and a series must
/// never write over another one's parts.
fn stem(series: &str, encrypted: bool, n: u32) -> String {
    // The names of folders say which apps someone uses. In an encrypted backup only the
    // manifest has them, as for apps (`app_key`).
    if encrypted {
        match SeriesKind::parse(series) {
            SeriesKind::Media { .. } => return format!("media/{n:04}"),
            SeriesKind::AppMedia { .. } => return format!("appmedia/{n:04}"),
            _ => {}
        }
    }
    let name = windows_safe_name(series);
    if n == 1 { name } else { format!("{name}~{n}") }
}

#[derive(Debug, Clone)]
pub struct PartSpec {
    pub root: PathBuf,
    pub series: String,
    pub category: CategoryId,
    pub level: i32,
    pub split_bytes: u64,
    pub password: Option<Password>,
    pub work_factor: Option<u8>,
}

type FileSink = HashWriter<BufWriter<AtomicFile>>;

enum PartOutput {
    Plain(FileSink),
    Age(age::stream::StreamWriter<FileSink>),
}

impl Write for PartOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            PartOutput::Plain(w) => w.write(buf),
            PartOutput::Age(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            PartOutput::Plain(w) => w.flush(),
            PartOutput::Age(w) => w.flush(),
        }
    }
}

impl PartOutput {
    fn finish(self) -> io::Result<FileSink> {
        match self {
            PartOutput::Plain(w) => Ok(w),
            PartOutput::Age(w) => w.finish(),
        }
    }
}

struct OpenPart {
    rel: String,
    /// Its first entry: in a part that is too large for the drive, the file that is.
    first: String,
    tar: tar::Builder<zstd::stream::write::Encoder<'static, PartOutput>>,
    entries: u64,
    uncompressed: u64,
}

/// Writes one series. Unless it is finished, all its parts are removed: half a series is of
/// no use, and on a full disk it takes the room of what is needed.
pub struct PartSeriesWriter {
    spec: PartSpec,
    /// Once set, no more entries: the series is thrown away (`StopFlag`).
    stop: Option<StopFlag>,
    /// File name stem of this series' parts, chosen when the first part opens.
    stem: Option<String>,
    next_index: u32,
    open: Option<OpenPart>,
    done: Vec<PartInfo>,
    /// What the parts are for: a backup, or a move that reads the old phone into them.
    source: Source,
}

impl PartSeriesWriter {
    pub fn new(spec: PartSpec) -> Self {
        PartSeriesWriter {
            spec,
            stop: None,
            stem: None,
            next_index: 1,
            open: None,
            done: Vec::new(),
            source: Source::Backup,
        }
    }

    /// Parts that a move reads the old phone into: what is said while they are written names
    /// the move, not a backup.
    pub fn written_from(mut self, source: Source) -> Self {
        self.source = source;
        self
    }

    pub fn source(&self) -> Source {
        self.source
    }

    fn open_next(&mut self, first: &str) -> Result<()> {
        let suffix = if self.spec.password.is_some() {
            ".age"
        } else {
            ""
        };
        let stem = match &self.stem {
            Some(s) => s.clone(),
            None => {
                let taken = |stem: &str| {
                    let first = self.spec.root.join(format!("{stem}.0001.tar.zst{suffix}"));
                    first.exists() || partial_path(&first).exists()
                };
                let stem = (1..)
                    .map(|n| stem(&self.spec.series, self.spec.password.is_some(), n))
                    .find(|s| !taken(s))
                    .expect("there is always another number");
                self.stem = Some(stem.clone());
                stem
            }
        };
        let rel = format!("{stem}.{:04}.tar.zst{suffix}", self.next_index);
        let fin = self.spec.root.join(&rel);
        if let Some(parent) = fin.parent() {
            private::create_dir_all(parent)?;
        }
        let hw = HashWriter::new(BufWriter::new(AtomicFile::create(&fin)?));
        let sealed = match &self.spec.password {
            Some(pw) => PartOutput::Age(encrypt_writer(hw, pw, self.spec.work_factor)?),
            None => PartOutput::Plain(hw),
        };
        let z = zstd::stream::write::Encoder::new(sealed, self.spec.level)?;
        self.open = Some(OpenPart {
            rel,
            first: first.into(),
            tar: tar::Builder::new(z),
            entries: 0,
            uncompressed: 0,
        });
        self.next_index += 1;
        Ok(())
    }

    fn close_open(&mut self) -> Result<()> {
        let Some(part) = self.open.take() else {
            return Ok(());
        };
        let first = part.first.clone();
        let part = self.close(part).map_err(|e| explain_too_large(e, &first))?;
        self.done.push(part);
        Ok(())
    }

    fn close(&self, p: OpenPart) -> Result<PartInfo> {
        let z = p.tar.into_inner()?;
        let sealed = z.finish()?;
        let (out, sha256, bytes) = sealed.finish()?.finish();
        atomic_file::commit(out)?;
        Ok(PartInfo {
            path: p.rel,
            series: self.spec.series.clone(),
            category: self.spec.category,
            sha256,
            bytes,
            entries: p.entries,
            uncompressed_bytes: p.uncompressed,
        })
    }

    /// When `flag` is set, the next entry is refused with `Error::Stopped`.
    pub fn stops_on(&mut self, flag: StopFlag) {
        self.stop = Some(flag);
    }

    pub fn append(&mut self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        if self.stop.as_ref().is_some_and(StopFlag::is_set) {
            return Err(Error::Stopped);
        }
        let content = entry.kind.file_size().unwrap_or(0);
        let full = match &self.open {
            None => true,
            Some(p) => {
                let with_this = p.uncompressed.saturating_add(tar_bytes(content));
                p.uncompressed >= self.spec.split_bytes
                    || with_this > most_bytes(self.spec.split_bytes)
            }
        };
        if full {
            self.close_open()?;
            self.open_next(&entry.path)?;
        }
        let p = self.open.as_mut().expect("opened above");
        let size = append_entry(&mut p.tar, entry, data)
            .map_err(|e| explain_too_large(e.into(), &p.first))?;
        p.entries += 1;
        p.uncompressed += tar_bytes(size);
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<PartInfo>> {
        self.close_open()?;
        Ok(std::mem::take(&mut self.done))
    }

    /// Removes what was written. The same happens to a writer that is dropped, also when
    /// `finish` fails.
    pub fn abort(self) {}

    /// Removes what was written, and begins again with the first part.
    pub fn start_over(&mut self) {
        self.open = None;
        for part in self.done.drain(..) {
            // A part that stays is not in the manifest, so nothing reads it.
            let _ = fs::remove_file(self.spec.root.join(&part.path));
        }
        self.next_index = 1;
    }
}

impl Drop for PartSeriesWriter {
    fn drop(&mut self) {
        self.start_over();
    }
}

/// The drive refused a part because of its size. That is one large file: see `most_bytes`.
fn explain_too_large(e: Error, file: &str) -> Error {
    match e {
        Error::Io(io) if io.kind() == io::ErrorKind::FileTooLarge => Error::Io(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "{file}: too large for the drive the backup goes to. A FAT32 drive holds files up to 4 GB; use a drive with exFAT, or leave this file out"
            ),
        )),
        e => e,
    }
}

/// Writes one small JSON file as an entry (Wi-Fi networks, device IDs).
pub fn append_json_entry<T: serde::Serialize>(
    w: &mut PartSeriesWriter,
    name: &str,
    value: &T,
) -> Result<()> {
    let json = serde_json::to_vec_pretty(value)?;
    let meta = EntryMeta {
        path: name.to_string(),
        mtime: crate::time::now_secs(),
        mode: 0o600,
        kind: EntryKind::File {
            size: json.len() as u64,
        },
    };
    w.append(&meta, &mut json.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic_file::noise;
    use crate::atomic_file::small_disk::SmallDisk;
    use crate::checksum::sha256_file;
    use crate::format::crypto::Password;
    use crate::format::part_reader::{SeriesReader, open_part, verify_checksum};
    use crate::model::category::CategoryId;
    use std::path::Path;

    fn spec(root: &Path, split: u64, pw: Option<&str>) -> PartSpec {
        PartSpec {
            root: root.to_path_buf(),
            series: "media/DCIM".into(),
            category: CategoryId::Photos,
            level: 3,
            split_bytes: split,
            password: pw.map(Password::new),
            work_factor: Some(10),
        }
    }

    fn file(path: &str, data: &[u8], mtime: u64) -> (EntryMeta, Vec<u8>) {
        (
            EntryMeta {
                path: path.into(),
                mtime,
                mode: 0o660,
                kind: EntryKind::File {
                    size: data.len() as u64,
                },
            },
            data.to_vec(),
        )
    }

    fn write(spec: PartSpec, items: &[(EntryMeta, Vec<u8>)]) -> Vec<PartInfo> {
        let mut w = PartSeriesWriter::new(spec);
        for (meta, data) in items {
            w.append(meta, &mut data.as_slice()).unwrap();
        }
        w.finish().unwrap()
    }

    fn read_all(
        root: &Path,
        parts: &[PartInfo],
        pw: Option<&Password>,
    ) -> Vec<(String, Vec<u8>, u64)> {
        let mut out = Vec::new();
        for p in parts {
            verify_checksum(root, p).unwrap();
            let mut ar = open_part(root, p, pw).unwrap();
            for e in ar.entries().unwrap() {
                let mut e = e.unwrap();
                let path = e.path().unwrap().to_string_lossy().to_string();
                let mtime = e.header().mtime().unwrap();
                let mut data = Vec::new();
                e.read_to_end(&mut data).unwrap();
                out.push((path, data, mtime));
            }
        }
        out
    }

    fn long_name() -> String {
        format!("DCIM/{}/é ü.jpg", "d".repeat(150))
    }

    #[test]
    fn round_trip_splits_and_keeps_long_paths_and_mtimes() {
        let tmp = tempfile::tempdir().unwrap();
        let items = vec![
            (
                EntryMeta {
                    path: "DCIM".into(),
                    mtime: 5,
                    mode: 0o771,
                    kind: EntryKind::Dir,
                },
                vec![],
            ),
            file("DCIM/a.jpg", &[1u8; 600], 1_577_934_245),
            file(&long_name(), b"long", 7),
            file("DCIM/c.jpg", b"c", 8),
        ];
        let parts = write(spec(tmp.path(), 1024, None), &items);
        assert!(parts.len() >= 2, "1 KiB threshold must split");
        assert_eq!(parts[0].path, "media/DCIM.0001.tar.zst");
        assert_eq!(parts[1].path, "media/DCIM.0002.tar.zst");
        assert_eq!(parts.iter().map(|p| p.entries).sum::<u64>(), 4);
        let got = read_all(tmp.path(), &parts, None);
        assert_eq!(
            got[1],
            ("DCIM/a.jpg".to_string(), vec![1u8; 600], 1_577_934_245)
        );
        assert_eq!(got[2].0, long_name());
        assert!(walk(tmp.path()).iter().all(|p| !p.ends_with(".partial")));
        assert_eq!(
            sha256_file(&tmp.path().join(&parts[0].path)).unwrap(),
            parts[0].sha256
        );
    }

    #[test]
    fn file_names_are_windows_safe() {
        assert_eq!(windows_safe_name("media/DCIM"), "media/DCIM");
        assert_eq!(
            windows_safe_name("media/Notes: 2020?"),
            "media/Notes_ 2020_"
        );
        assert_eq!(windows_safe_name("media/odd."), "media/odd_");
    }

    #[test]
    fn series_whose_file_names_collide_both_survive() {
        let tmp = tempfile::tempdir().unwrap();
        let mut a = spec(tmp.path(), DEFAULT_SPLIT_BYTES, None);
        a.series = "media/Notes ".into();
        let mut b = a.clone();
        b.series = "media/Notes_".into();
        let pa = write(a, &[file("Notes /a.txt", b"first", 1)]);
        let pb = write(b, &[file("Notes_/b.txt", b"second", 2)]);
        assert_ne!(pa[0].path, pb[0].path);
        assert_eq!(read_all(tmp.path(), &pa, None)[0].1, b"first");
        assert_eq!(read_all(tmp.path(), &pb, None)[0].1, b"second");
    }

    /// Two folders, one of them called like a number, and a second part.
    #[test]
    fn encrypted_media_parts_have_numbers_and_never_share_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for series in ["media/Telegram", "media/0001"] {
            let mut s = spec(tmp.path(), 1024, Some("pw"));
            s.series = series.into();
            let files = [file("x/a", &[1; 2000], 1), file("x/b", &[2; 2000], 1)];
            let parts = write(s, &files);
            assert!(parts.iter().all(|p| p.series == series));
            paths.extend(parts.into_iter().map(|p| p.path));
        }
        let expected = ["0001.0001", "0001.0002", "0002.0001", "0002.0002"];
        assert_eq!(paths, expected.map(|n| format!("media/{n}.tar.zst.age")));
        let mut wifi = spec(tmp.path(), 1024, Some("pw"));
        wifi.series = "wifi".into();
        let parts = write(wifi, &[file("wifi.json", b"{}", 1)]);
        assert_eq!(parts[0].path, "wifi.0001.tar.zst.age");
    }

    #[test]
    fn part_paths_must_stay_inside_the_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("backup");
        let parts = write(
            spec(&root, DEFAULT_SPLIT_BYTES, None),
            &[file("DCIM/a.jpg", b"a", 1)],
        );
        let outside = tmp.path().join("outside.tar.zst");
        std::fs::copy(root.join(&parts[0].path), &outside).unwrap();
        for path in [
            "../outside.tar.zst".to_string(),
            outside.display().to_string(),
        ] {
            let mut p = parts[0].clone();
            p.path = path;
            assert!(
                matches!(verify_checksum(&root, &p), Err(Error::UnsafePath(_))),
                "{}",
                p.path
            );
            assert!(matches!(
                open_part(&root, &p, None),
                Err(Error::UnsafePath(_))
            ));
        }
    }

    #[test]
    fn a_single_big_file_is_never_split() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = write(
            spec(tmp.path(), 1024, None),
            &[file("DCIM/big.mp4", &[9u8; 10_000], 1)],
        );
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].entries, 1);
    }

    /// FAT32 holds files up to 4 GiB, twice the split size. Only one file that is larger by
    /// itself may pass that.
    #[test]
    fn a_part_does_not_grow_past_twice_the_split_size_because_of_its_last_file() {
        let tmp = tempfile::tempdir().unwrap();
        let sizes = [6000, 15_000, 500, 500, 30_000, 500];
        let items: Vec<_> = sizes
            .iter()
            .map(|n| file(&format!("DCIM/{n}"), &noise(*n), 1))
            .collect();
        let parts = write(spec(tmp.path(), 10_000, None), &items);
        let entries: Vec<u64> = parts.iter().map(|p| p.entries).collect();
        assert_eq!(entries, [1, 1, 2, 1, 1], "{parts:?}");
        let over = |p: &&PartInfo| p.uncompressed_bytes > 20_000 - 20_000 / 128;
        assert_eq!(parts.iter().filter(over).count(), 1);
        assert_eq!(read_all(tmp.path(), &parts, None).len(), sizes.len());
    }

    #[test]
    fn encrypted_round_trip_and_wrong_password() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = write(
            spec(tmp.path(), DEFAULT_SPLIT_BYTES, Some("hunter2")),
            &[file("DCIM/a.jpg", b"secret", 1)],
        );
        assert_eq!(parts[0].path, "media/0001.0001.tar.zst.age");
        let good = Password::new("hunter2");
        assert_eq!(read_all(tmp.path(), &parts, Some(&good))[0].1, b"secret");
        let bad = Password::new("nope");
        assert!(matches!(
            open_part(tmp.path(), &parts[0], Some(&bad)),
            Err(Error::WrongPassword)
        ));
        assert!(matches!(
            open_part(tmp.path(), &parts[0], None),
            Err(Error::Usage(_))
        ));
    }

    #[test]
    fn tampering_is_detected() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = write(
            spec(tmp.path(), DEFAULT_SPLIT_BYTES, None),
            &[file("DCIM/a.jpg", b"abc", 1)],
        );
        let path = tmp.path().join(&parts[0].path);
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
        assert!(matches!(
            verify_checksum(tmp.path(), &parts[0]),
            Err(Error::Checksum(_))
        ));
    }

    #[test]
    fn json_entries_round_trip_and_refuse_what_is_missing_or_too_big() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(spec(tmp.path(), DEFAULT_SPLIT_BYTES, Some("pw")));
        append_json_entry(&mut w, "a.json", &vec!["x".to_string(), "y".to_string()]).unwrap();
        let big = EntryMeta {
            path: "big.json".into(),
            mtime: 1,
            mode: 0o600,
            kind: EntryKind::File {
                size: 16 * 1024 * 1024 + 1,
            },
        };
        w.append(&big, &mut io::repeat(b' ').take(16 * 1024 * 1024 + 1))
            .unwrap();
        let parts = w.finish().unwrap();
        let pw = Password::new("pw");
        let series = SeriesReader::new(tmp.path(), &parts, Some(&pw));
        let got: Vec<String> = series.read_json_entry("a.json").unwrap();
        assert_eq!(got, ["x", "y"]);
        let missing = series.read_json_entry::<Vec<String>>("b.json");
        assert!(matches!(missing, Err(Error::Format(_))), "{missing:?}");
        let big = series.read_json_entry::<String>("big.json");
        assert!(
            matches!(&big, Err(Error::Format(m)) if m.contains("too big")),
            "{big:?}"
        );
    }

    /// A hand-made part whose tar claims a 10 MiB file name: refused while reading, before
    /// the tar crate would read the whole name into memory.
    #[test]
    fn a_hand_made_part_with_a_huge_header_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = crate::format::tar_guard::tests::long_name_header(10 << 20);
        let z = zstd::stream::encode_all(raw.as_slice(), 3).unwrap();
        std::fs::write(tmp.path().join("evil.tar.zst"), &z).unwrap();
        let part = PartInfo {
            path: "evil.tar.zst".into(),
            series: "media/DCIM".into(),
            category: CategoryId::Photos,
            sha256: sha256_file(&tmp.path().join("evil.tar.zst")).unwrap(),
            bytes: z.len() as u64,
            entries: 1,
            uncompressed_bytes: raw.len() as u64,
        };
        let mut ar = open_part(tmp.path(), &part, None).unwrap();
        let err = ar
            .entries()
            .unwrap()
            .next()
            .unwrap()
            .map(|_| ())
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert!(err.to_string().contains("10485760"), "{err}");
    }

    /// Small files are still in the buffers when the last part is closed, so that is where a
    /// full disk shows. The part before was already finished.
    #[test]
    fn a_disk_full_while_the_last_part_is_closed_leaves_nothing_of_the_series() {
        let tmp = tempfile::tempdir().unwrap();
        let _disk = SmallDisk::new(tmp.path(), 7000);
        let mut w = PartSeriesWriter::new(spec(tmp.path(), 1024, None));
        for name in ["DCIM/a.jpg", "DCIM/b.jpg"] {
            let (meta, data) = file(name, &noise(5000), 1);
            w.append(&meta, &mut data.as_slice()).unwrap();
        }
        assert!(tmp.path().join("media/DCIM.0001.tar.zst").is_file());
        let err = w.finish().unwrap_err();
        assert!(err.ends_job(), "{err}");
        assert_eq!(walk(tmp.path()), Vec::<String>::new());
    }

    /// The same when a part in the middle is closed because the next one starts.
    #[test]
    fn a_disk_full_while_a_part_is_split_leaves_nothing_of_the_series() {
        let tmp = tempfile::tempdir().unwrap();
        let _disk = SmallDisk::new(tmp.path(), 7000);
        let mut w = PartSeriesWriter::new(spec(tmp.path(), 1024, Some("pw")));
        let (meta, data) = file("DCIM/a.jpg", &noise(5000), 1);
        w.append(&meta, &mut data.as_slice()).unwrap();
        w.append(&meta, &mut data.as_slice()).unwrap();
        let err = w.append(&meta, &mut data.as_slice()).unwrap_err();
        assert!(err.ends_job(), "{err}");
        w.abort();
        assert_eq!(walk(tmp.path()), Vec::<String>::new());
    }

    #[test]
    fn a_series_that_starts_over_has_nothing_of_the_first_try() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(spec(tmp.path(), 1_000, None));
        for i in 0..5 {
            let (meta, data) = file(&format!("DCIM/old{i}.jpg"), &noise(2_000), 1);
            w.append(&meta, &mut data.as_slice()).unwrap();
        }
        w.start_over();
        assert!(walk(tmp.path()).is_empty(), "{:?}", walk(tmp.path()));
        let (meta, data) = file("DCIM/new.jpg", b"new", 7);
        w.append(&meta, &mut data.as_slice()).unwrap();
        let parts = w.finish().unwrap();
        assert_eq!((walk(tmp.path()).len(), parts.len()), (1, 1));
        assert_eq!(parts[0].path, "media/DCIM.0001.tar.zst");
        let read = read_all(tmp.path(), &parts, None);
        assert_eq!(read, [("DCIM/new.jpg".to_string(), b"new".to_vec(), 7)]);
    }

    #[test]
    fn abort_removes_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let mut w = PartSeriesWriter::new(spec(tmp.path(), 1024, None));
        w.append(
            &file("DCIM/a.jpg", &[1u8; 2000], 1).0,
            &mut [1u8; 2000].as_slice(),
        )
        .unwrap();
        w.append(&file("DCIM/b.jpg", b"b", 1).0, &mut b"b".as_slice())
            .unwrap();
        w.abort();
        assert!(walk(tmp.path()).iter().all(|p| !p.contains("DCIM.")));
    }

    fn walk(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p.to_string_lossy().to_string());
            }
        }
        out
    }
}
