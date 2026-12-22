//! Finds adb, or asks to download it.

use phonehop_core::device::adb::Adb;
use phonehop_core::device::adb_program;
use phonehop_core::state_dir::state_dir;
use phonehop_core::{Error, Result};

use crate::cli::Cli;
use crate::prompt;

/// The adb to use: the user's own, or phonehop's copy, downloaded when the user agrees.
pub fn adb(cli: &Cli) -> Result<Adb> {
    if let Some(p) = adb_program::locate_from_env(cli.adb.as_deref())? {
        return Ok(Adb::new(p));
    }
    let pinned = adb_program::pinned_for_host().ok_or(Error::AdbNotFound)?;
    let ask = !cli.download_adb && prompt::can_ask();
    if !cli.download_adb && !ask {
        return Err(Error::AdbNotFound);
    }
    if ask && !prompt::download_adb(&state_dir())? {
        return Err(Error::AdbNotFound);
    }
    let path = adb_program::download(&state_dir(), &pinned, &adb_program::http_fetch)?;
    Ok(Adb::new(path))
}
