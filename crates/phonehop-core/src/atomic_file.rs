//! Files that are complete or not there: written as `<name>.partial`, then moved into place.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use crate::Result;

/// Where `path` is written until it is complete.
pub fn partial_path(path: &Path) -> PathBuf {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    partial.into()
}

/// Moves a finished `partial_path(path)` to `path`, once it is safely on the disk.
pub fn commit(out: BufWriter<File>, path: &Path) -> Result<()> {
    let file = out.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    drop(file);
    fs::rename(partial_path(path), path)?;
    Ok(())
}

/// Writes the whole file with `write`, which gives the writer back when it is done.
pub fn write(
    path: &Path,
    write: impl FnOnce(BufWriter<File>) -> Result<BufWriter<File>>,
) -> Result<()> {
    commit(
        write(BufWriter::new(File::create(partial_path(path))?))?,
        path,
    )
}
