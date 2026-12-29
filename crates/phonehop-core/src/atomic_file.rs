//! Files that are complete or not there: written as `<name>.partial`, then moved into place.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::{Result, private};

/// Where `path` is written until it is complete.
pub fn partial_path(path: &Path) -> PathBuf {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    partial.into()
}

/// Windows says "disk full" when a file on a FAT32 drive would pass 4 GiB. Its last cluster
/// must fit too, so the error can come this much earlier.
const FAT32_LARGEST: u64 = 4 * 1024 * 1024 * 1024 - 128 * 1024;

/// A "disk full" at `size` bytes is about the size when that is more than the drive takes, and
/// the drive would still have room.
fn is_size_limit(size: u64, largest: u64, free: u64) -> bool {
    size > largest && free > 1024 * 1024
}

/// A file that is still being written, as `partial_path(path)`. Unless it gets its name with
/// `commit`, it is removed: a full disk must not stay full because of a file nobody can use.
pub struct AtomicFile {
    path: PathBuf,
    /// None once it is closed: Windows neither renames nor removes an open file.
    file: Option<File>,
    written: u64,
    committed: bool,
}

impl AtomicFile {
    pub fn create(path: &Path) -> Result<AtomicFile> {
        #[cfg(test)]
        small_disk::takes_name(&partial_path(path))?;
        Ok(AtomicFile {
            path: path.into(),
            file: Some(
                private::file_options()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(partial_path(path))?,
            ),
            written: 0,
            committed: false,
        })
    }

    /// Waits until everything written so far is on the disk.
    pub fn sync(&mut self) -> Result<()> {
        Ok(self.open()?.sync_all()?)
    }

    fn open(&mut self) -> io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("the file is closed"))
    }

    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(test)]
        let buf = &buf[..small_disk::room_for(&self.path, buf.len())?];
        self.open()?.write(buf)
    }

    /// Whether a "disk full" while writing `wanted` more bytes is about this file's size.
    fn too_large_for_drive(&self, wanted: usize) -> bool {
        let wanted = wanted as u64;
        #[cfg(not(test))]
        let (largest, free) = (FAT32_LARGEST, fs4::available_space(self.folder()));
        #[cfg(test)]
        let (largest, free) = small_disk::limits(self.folder(), FAT32_LARGEST);
        let size = self.written.saturating_add(wanted);
        free.is_ok_and(|free| is_size_limit(size, largest, free.saturating_sub(wanted)))
    }

    fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Moves the file to its name, once it is safely on the disk.
    fn commit(mut self) -> Result<()> {
        self.sync()?;
        self.file = None;
        fs::rename(partial_path(&self.path), &self.path)?;
        self.committed = true;
        // The new name is on the disk only when the folder is, too. Not every drive can do
        // this for a folder (Windows never), and the file itself is safe already.
        #[cfg(unix)]
        let _ = File::open(self.folder()).and_then(|folder| folder.sync_all());
        Ok(())
    }

    /// Gives a finished file its date (seconds since 1970) and its name, without waiting for the
    /// disk: for files that can be made again. The answer: whether the drive took the date. FAT32
    /// knows none before 1980.
    pub fn place(mut self, date: Option<u64>) -> Result<bool> {
        let file = self.open()?;
        let kept = date.is_none_or(|secs| {
            let when = UNIX_EPOCH.checked_add(Duration::from_secs(secs));
            when.is_some_and(|t| file.set_modified(t).is_ok())
        });
        self.file = None;
        fs::rename(partial_path(&self.path), &self.path)?;
        self.committed = true;
        Ok(kept)
    }
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        self.file = None;
        if !self.committed {
            // Nothing more can be done here; a leftover `.partial` file is never read.
            let _ = fs::remove_file(partial_path(&self.path));
        }
    }
}

impl Write for AtomicFile {
    /// A file that is too large for the drive is `FileTooLarge`, on every system.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.write_some(buf) {
            Ok(n) => {
                self.written += n as u64;
                Ok(n)
            }
            Err(e)
                if e.kind() == io::ErrorKind::StorageFull
                    && self.too_large_for_drive(buf.len()) =>
            {
                Err(io::Error::new(io::ErrorKind::FileTooLarge, e))
            }
            Err(e) => Err(e),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.open()?.flush()
    }
}

/// Moves a finished file to its name, once it is safely on the disk.
pub fn commit(out: BufWriter<AtomicFile>) -> Result<()> {
    out.into_inner().map_err(|e| e.into_error())?.commit()
}

/// Writes the whole file with `write`, which gives the writer back when it is done.
pub fn write(
    path: &Path,
    write: impl FnOnce(BufWriter<AtomicFile>) -> Result<BufWriter<AtomicFile>>,
) -> Result<()> {
    commit(write(BufWriter::new(AtomicFile::create(path)?))?)
}

/// Bytes that do not get smaller when they are compressed.
pub fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15_u64;
    let words = std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x.to_le_bytes()
    });
    words.flatten().take(len).collect()
}

/// A computer disk that fills up, for tests.
#[cfg(test)]
pub(crate) mod small_disk {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};

    use crate::atomic_file::partial_path;

    thread_local! {
        static DISK: RefCell<Option<Disk>> = const { RefCell::new(None) };
    }

    struct Disk {
        folder: PathBuf,
        bytes: u64,
        largest_file: u64,
        too_large: io::ErrorKind,
        /// It takes no name with this text in it.
        refused: Option<String>,
        /// It takes no name longer than this, in bytes.
        longest_name: usize,
        /// It takes no new file or folder any more, with this error.
        refuses_all: Option<io::ErrorKind>,
    }

    /// While this lives, the files below `folder` have room for `bytes` in all, as on a disk
    /// of that size: what is deleted makes room again. Holds for `AtomicFile`s this thread
    /// writes.
    pub struct SmallDisk;

    impl SmallDisk {
        pub fn new(folder: &Path, bytes: u64) -> SmallDisk {
            SmallDisk::with_both(folder, bytes, u64::MAX, io::ErrorKind::FileTooLarge)
        }

        /// A drive like FAT32, which refuses files over a certain size with the error
        /// `too_large`: `FileTooLarge` on macOS and Linux, `StorageFull` on Windows.
        pub fn with_largest_file(
            folder: &Path,
            largest_file: u64,
            too_large: io::ErrorKind,
        ) -> SmallDisk {
            SmallDisk::with_both(folder, u64::MAX, largest_file, too_large)
        }

        /// A drive that refuses the names of files and folders with `text` in them, as APFS
        /// does for a character that the system does not know.
        pub fn with_refused_name(folder: &Path, text: &str) -> SmallDisk {
            let disk = SmallDisk::new(folder, u64::MAX);
            DISK.with_borrow_mut(|d| {
                if let Some(d) = d {
                    d.refused = Some(text.into());
                }
            });
            disk
        }

        /// A drive that takes names of up to `bytes`, as eCryptfs takes 143 in some encrypted
        /// folders of a NAS.
        pub fn with_longest_name(folder: &Path, bytes: usize) -> SmallDisk {
            let disk = SmallDisk::new(folder, u64::MAX);
            DISK.with_borrow_mut(|d| {
                if let Some(d) = d {
                    d.longest_name = bytes;
                }
            });
            disk
        }

        pub fn with_both(
            folder: &Path,
            bytes: u64,
            largest_file: u64,
            too_large: io::ErrorKind,
        ) -> SmallDisk {
            DISK.set(Some(Disk {
                folder: folder.into(),
                bytes,
                largest_file,
                too_large,
                refused: None,
                longest_name: usize::MAX,
                refuses_all: None,
            }));
            SmallDisk
        }
    }

    impl Drop for SmallDisk {
        fn drop(&mut self) {
            DISK.set(None);
        }
    }

    /// From now on the disk takes no new file or folder, with the error `kind`: as a drive that
    /// turned read-only (`ReadOnlyFilesystem`), lost its permissions (`PermissionDenied`) or is
    /// full (`StorageFull`).
    pub fn refuse_all(kind: io::ErrorKind) {
        DISK.with_borrow_mut(|d| {
            if let Some(d) = d {
                d.refuses_all = Some(kind);
            }
        });
    }

    /// The error of such a disk when it does not take the name of `path`.
    pub fn takes_name(path: &Path) -> io::Result<()> {
        let refuses_all = |d: &Disk| d.refuses_all.filter(|_| path.starts_with(&d.folder));
        if let Some(kind) = DISK.with_borrow(|disk| disk.as_ref().and_then(refuses_all)) {
            return Err(kind.into());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let refuses = |d: &Disk| {
            let text = d.refused.as_ref();
            let refused = text.is_some_and(|text| name.contains(text));
            path.starts_with(&d.folder) && (refused || name.len() > d.longest_name)
        };
        match DISK.with_borrow(|disk| disk.as_ref().is_some_and(refuses)) {
            true => Err(io::ErrorKind::InvalidFilename.into()),
            false => Ok(()),
        }
    }

    /// How many of `wanted` bytes still fit; the error of such a disk when none do.
    pub(super) fn room_for(file: &Path, wanted: usize) -> io::Result<usize> {
        DISK.with_borrow(|disk| match disk {
            Some(d) if wanted > 0 && file.starts_with(&d.folder) => {
                let written = std::fs::metadata(partial_path(file))?.len();
                let in_file = d.largest_file.saturating_sub(written);
                let on_disk = d.bytes.saturating_sub(used(&d.folder));
                if in_file == 0 {
                    return Err(d.too_large.into());
                }
                if on_disk == 0 {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                let room = usize::try_from(in_file.min(on_disk)).unwrap_or(usize::MAX);
                Ok(wanted.min(room))
            }
            _ => Ok(wanted),
        })
    }

    /// The largest file of this disk (`largest` when there is none) and its free space.
    pub(super) fn limits(folder: &Path, largest: u64) -> (u64, io::Result<u64>) {
        DISK.with_borrow(|disk| match disk {
            Some(d) if folder.starts_with(&d.folder) => {
                let free = d.bytes.saturating_sub(used(&d.folder));
                (d.largest_file, Ok(free))
            }
            _ => (largest, fs4::available_space(folder)),
        })
    }

    /// The bytes of every file below `folder`.
    pub fn used(folder: &Path) -> u64 {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|e| {
                let path = e.unwrap().path();
                // Not the entry's own metadata: on Windows that has an old size while the
                // file is open.
                let meta = std::fs::metadata(&path).unwrap();
                if meta.is_dir() {
                    used(&path)
                } else {
                    meta.len()
                }
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic_file::small_disk::SmallDisk;

    /// Windows gives the same error for both; only the second one ends a backup.
    #[test]
    fn a_file_too_large_for_the_drive_is_not_a_full_disk() {
        use io::ErrorKind::{FileTooLarge, StorageFull};
        const MIB: u64 = 1024 * 1024;
        for (disk, expected) in [(100 * MIB, FileTooLarge), (10_000 + MIB / 2, StorageFull)] {
            let tmp = tempfile::tempdir().unwrap();
            let _disk = SmallDisk::with_both(tmp.path(), disk, 10_000, StorageFull);
            let mut file = AtomicFile::create(&tmp.path().join("part")).unwrap();
            let err = file.write_all(&[1; 10_001]).unwrap_err();
            assert_eq!(err.kind(), expected, "{disk}");
        }
        // A small file on a drive with room: a quota, for example.
        assert!(!is_size_limit(10_000, FAT32_LARGEST, 100 * MIB));
        assert!(is_size_limit(4096 * MIB, FAT32_LARGEST, 100 * MIB));
        assert!(!is_size_limit(4096 * MIB, FAT32_LARGEST, 0));
    }

    #[test]
    fn a_file_that_is_not_finished_is_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.json");
        let result = write(&path, |mut out| {
            out.write_all(b"half")?;
            out.flush()?;
            assert!(partial_path(&path).is_file());
            Err(crate::Error::Usage("stop".into()))
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
        write(&path, |mut out| {
            out.write_all(b"whole")?;
            Ok(out)
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"whole");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
