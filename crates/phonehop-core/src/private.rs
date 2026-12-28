//! Files and folders that only their owner can open, on systems that know such a thing.
//! Windows gives a new file the rights of its folder.

use std::fs::{DirBuilder, OpenOptions};
use std::io;
use std::path::Path;

/// Creates a folder; one that exists is an error.
pub fn create_dir(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    crate::atomic_file::small_disk::takes_name(path)?;
    dir_builder().create(path)
}

/// Creates a folder and those above it that are missing. One that exists stays as it is.
pub fn create_dir_all(path: &Path) -> io::Result<()> {
    dir_builder().recursive(true).create(path)
}

fn dir_builder() -> DirBuilder {
    #[allow(unused_mut)]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

/// How to open a file, so that a new one is private.
pub fn file_options() -> OpenOptions {
    #[allow(unused_mut)]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}
