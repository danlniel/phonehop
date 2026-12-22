//! Files that are complete or not there: written as `<name>.partial`, then moved into place.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::{Result, private};

/// Where `path` is written until it is complete.
pub fn partial_path(path: &Path) -> PathBuf {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    partial.into()
}

/// A file that is still being written, as `partial_path(path)`. Unless it gets its name with
/// `commit`, it is removed: a full disk must not stay full because of a file nobody can use.
pub struct AtomicFile {
    path: PathBuf,
    /// None once it is closed: Windows neither renames nor removes an open file.
    file: Option<File>,
    committed: bool,
}

impl AtomicFile {
    pub fn create(path: &Path) -> Result<AtomicFile> {
        Ok(AtomicFile {
            path: path.into(),
            file: Some(
                private::file_options()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(partial_path(path))?,
            ),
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

    /// Moves the file to its name, once it is safely on the disk.
    fn commit(mut self) -> Result<()> {
        self.sync()?;
        self.file = None;
        fs::rename(partial_path(&self.path), &self.path)?;
        self.committed = true;
        Ok(())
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
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(test)]
        let buf = &buf[..small_disk::room_for(&self.path, buf.len())?];
        self.open()?.write(buf)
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
    }

    /// While this lives, the files below `folder` have room for `bytes` in all, as on a disk
    /// of that size: what is deleted makes room again. Holds for `AtomicFile`s this thread
    /// writes.
    pub struct SmallDisk;

    impl SmallDisk {
        pub fn new(folder: &Path, bytes: u64) -> SmallDisk {
            DISK.set(Some(Disk {
                folder: folder.into(),
                bytes,
                largest_file: u64::MAX,
            }));
            SmallDisk
        }

        /// A drive like FAT32, which refuses files over a certain size.
        pub fn with_largest_file(folder: &Path, largest_file: u64) -> SmallDisk {
            DISK.set(Some(Disk {
                folder: folder.into(),
                bytes: u64::MAX,
                largest_file,
            }));
            SmallDisk
        }
    }

    impl Drop for SmallDisk {
        fn drop(&mut self) {
            DISK.set(None);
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
                    return Err(io::ErrorKind::FileTooLarge.into());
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
