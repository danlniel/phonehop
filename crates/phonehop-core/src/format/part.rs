use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::crypto::{Password, decrypt_reader, encrypt_writer};
use super::manifest::PartInfo;
use crate::model::capability::CategoryId;
use crate::{Error, Result};

pub const DEFAULT_SPLIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Series names keep the phone's real folder name; file names must also be valid on Windows.
pub fn file_safe(series: &str) -> String {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File { size: u64 },
    Symlink { target: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryMeta {
    pub path: String,
    pub mtime: u64,
    pub mode: u32,
    pub kind: EntryKind,
}

struct HashWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    bytes: u64,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

type FileSink = HashWriter<BufWriter<File>>;

enum Sealed {
    Plain(FileSink),
    Age(age::stream::StreamWriter<FileSink>),
}

impl Write for Sealed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Sealed::Plain(w) => w.write(buf),
            Sealed::Age(w) => w.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Sealed::Plain(w) => w.flush(),
            Sealed::Age(w) => w.flush(),
        }
    }
}

impl Sealed {
    fn finish(self) -> io::Result<FileSink> {
        match self {
            Sealed::Plain(w) => Ok(w),
            Sealed::Age(w) => w.finish(),
        }
    }
}

struct OpenPart {
    rel: String,
    tmp: PathBuf,
    fin: PathBuf,
    tar: tar::Builder<zstd::stream::write::Encoder<'static, Sealed>>,
    entries: u64,
    uncompressed: u64,
}

pub struct PartSeriesWriter {
    spec: PartSpec,
    /// File name stem of this series' parts, chosen when the first part opens.
    stem: Option<String>,
    next_index: u32,
    open: Option<OpenPart>,
    done: Vec<PartInfo>,
}

impl PartSeriesWriter {
    pub fn new(spec: PartSpec) -> Self {
        PartSeriesWriter {
            spec,
            stem: None,
            next_index: 1,
            open: None,
            done: Vec::new(),
        }
    }

    fn open_next(&mut self) -> Result<()> {
        let suffix = if self.spec.password.is_some() {
            ".age"
        } else {
            ""
        };
        let stem = match &self.stem {
            Some(s) => s.clone(),
            None => {
                // Different folder names can map to one file name ("Notes " and "Notes_"):
                // never write over another series' parts.
                let base = file_safe(&self.spec.series);
                let taken = |stem: &str| {
                    let first = self.spec.root.join(format!("{stem}.0001.tar.zst{suffix}"));
                    let mut partial = first.clone().into_os_string();
                    partial.push(".partial");
                    first.exists() || Path::new(&partial).exists()
                };
                let mut stem = base.clone();
                let mut n = 2;
                while taken(&stem) {
                    stem = format!("{base}~{n}");
                    n += 1;
                }
                self.stem = Some(stem.clone());
                stem
            }
        };
        let rel = format!("{stem}.{:04}.tar.zst{suffix}", self.next_index);
        let fin = self.spec.root.join(&rel);
        if let Some(parent) = fin.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp = fin.clone().into_os_string();
        tmp.push(".partial");
        let tmp = PathBuf::from(tmp);
        let hw = HashWriter {
            inner: BufWriter::new(File::create(&tmp)?),
            hasher: Sha256::new(),
            bytes: 0,
        };
        let sealed = match &self.spec.password {
            Some(pw) => Sealed::Age(encrypt_writer(hw, pw, self.spec.work_factor)?),
            None => Sealed::Plain(hw),
        };
        let z = zstd::stream::write::Encoder::new(sealed, self.spec.level)?;
        self.open = Some(OpenPart {
            rel,
            tmp,
            fin,
            tar: tar::Builder::new(z),
            entries: 0,
            uncompressed: 0,
        });
        self.next_index += 1;
        Ok(())
    }

    fn close_open(&mut self) -> Result<()> {
        let Some(p) = self.open.take() else {
            return Ok(());
        };
        let z = p.tar.into_inner()?;
        let sealed = z.finish()?;
        let hw = sealed.finish()?;
        let HashWriter {
            inner,
            hasher,
            bytes,
        } = hw;
        let file = inner.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&p.tmp, &p.fin)?;
        self.done.push(PartInfo {
            path: p.rel,
            series: self.spec.series.clone(),
            category: self.spec.category,
            sha256: hex(&hasher.finalize()),
            bytes,
            entries: p.entries,
            uncompressed_bytes: p.uncompressed,
        });
        Ok(())
    }

    pub fn append(&mut self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        let full = match &self.open {
            None => true,
            Some(p) => p.uncompressed >= self.spec.split_bytes,
        };
        if full {
            self.close_open()?;
            self.open_next()?;
        }
        let p = self.open.as_mut().expect("opened above");
        let size = append_entry(&mut p.tar, entry, data)?;
        p.entries += 1;
        p.uncompressed += 512 + size.div_ceil(512) * 512;
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<PartInfo>> {
        self.close_open()?;
        Ok(self.done)
    }

    pub fn abort(mut self) {
        if let Some(p) = self.open.take() {
            drop(p.tar);
            let _ = fs::remove_file(&p.tmp);
        }
        for d in &self.done {
            let _ = fs::remove_file(self.spec.root.join(&d.path));
        }
    }
}

/// Append one entry with a fresh header: keeps path, mtime, mode and type; drops uid/gid.
/// Returns the file size (0 for directories and links). Shared by backup and restore.
pub fn append_entry<W: Write>(
    b: &mut tar::Builder<W>,
    entry: &EntryMeta,
    data: &mut dyn Read,
) -> io::Result<u64> {
    let mut h = tar::Header::new_gnu();
    h.set_mtime(entry.mtime);
    h.set_mode(entry.mode);
    h.set_uid(0);
    h.set_gid(0);
    match &entry.kind {
        EntryKind::Dir => {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_size(0);
            b.append_data(&mut h, &entry.path, io::empty())?;
            Ok(0)
        }
        EntryKind::File { size } => {
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(*size);
            b.append_data(&mut h, &entry.path, data)?;
            Ok(*size)
        }
        EntryKind::Symlink { target } => {
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, &entry.path, target)?;
            Ok(0)
        }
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

/// Largest JSON entry `read_json_entry` reads (a hand-made backup may claim anything).
pub const MAX_JSON_ENTRY: u64 = 16 * 1024 * 1024;

/// Reads the JSON entry `name` from a series (checksums first; at most 16 MiB).
pub fn read_json_entry<T: serde::de::DeserializeOwned>(
    root: &Path,
    parts: &[PartInfo],
    password: Option<&Password>,
    name: &str,
) -> Result<T> {
    for p in parts {
        verify_checksum(root, p)?;
    }
    for part in parts {
        let mut ar = open_part(root, part, password)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            if e.path()?.to_string_lossy() != name {
                continue;
            }
            if e.size() > MAX_JSON_ENTRY {
                return Err(Error::Format(format!("{name} is too big")));
            }
            let mut buf = Vec::new();
            e.read_to_end(&mut buf)?;
            return Ok(serde_json::from_slice(&buf)?);
        }
    }
    Err(Error::Format(format!("the backup part has no {name}")))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = BufReader::new(File::open(path)?);
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

/// The file of a part a backup lists: only a plain relative path inside the backup folder
/// (no `..`, no root, no drive), since the backup may come from anyone.
pub fn part_file(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = Path::new(rel);
    let plain = !rel.is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if plain {
        Ok(root.join(p))
    } else {
        Err(Error::UnsafePath(rel.to_string()))
    }
}

pub fn verify_checksum(root: &Path, part: &PartInfo) -> Result<()> {
    let path = part_file(root, &part.path)?;
    let ok = path.is_file()
        && fs::metadata(&path)?.len() == part.bytes
        && sha256_file(&path)? == part.sha256;
    if ok {
        Ok(())
    } else {
        Err(Error::Checksum(part.path.clone()))
    }
}

pub fn open_part(
    root: &Path,
    part: &PartInfo,
    password: Option<&Password>,
) -> Result<tar::Archive<Box<dyn Read>>> {
    let f = BufReader::new(File::open(part_file(root, &part.path)?)?);
    let plain: Box<dyn Read> = if part.path.ends_with(".age") {
        let pw = password
            .ok_or_else(|| Error::Usage("this backup is encrypted; a password is needed".into()))?;
        Box::new(decrypt_reader(f, pw)?)
    } else {
        Box::new(f)
    };
    let z: Box<dyn Read> = Box::new(super::tar_guard::TarGuard::new(
        zstd::stream::read::Decoder::new(plain)?,
    ));
    Ok(tar::Archive::new(z))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::crypto::Password;
    use crate::model::capability::CategoryId;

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
        assert_eq!(file_safe("media/DCIM"), "media/DCIM");
        assert_eq!(file_safe("media/Notes: 2020?"), "media/Notes_ 2020_");
        assert_eq!(file_safe("media/odd."), "media/odd_");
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

    #[test]
    fn encrypted_round_trip_and_wrong_password() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = write(
            spec(tmp.path(), DEFAULT_SPLIT_BYTES, Some("hunter2")),
            &[file("DCIM/a.jpg", b"secret", 1)],
        );
        assert_eq!(parts[0].path, "media/DCIM.0001.tar.zst.age");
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
        let got: Vec<String> = read_json_entry(tmp.path(), &parts, Some(&pw), "a.json").unwrap();
        assert_eq!(got, ["x", "y"]);
        let missing = read_json_entry::<Vec<String>>(tmp.path(), &parts, Some(&pw), "b.json");
        assert!(matches!(missing, Err(Error::Format(_))), "{missing:?}");
        let big = read_json_entry::<String>(tmp.path(), &parts, Some(&pw), "big.json");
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
