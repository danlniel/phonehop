//! Free space in the phone's shared storage.

use crate::Result;
use crate::device::cmd::Cmd;
use crate::device::parse::parse_df_available_kb;
use crate::device::{Device, STORAGE_ROOT};

/// Space a restore leaves free on the phone: Android slows down and apps fail when storage
/// is nearly full, and folders and file system overhead are not counted per file.
pub const RESTORE_RESERVE_BYTES: u64 = 100 * 1024 * 1024;

fn df() -> Cmd {
    Cmd::new("df").args(["-k", STORAGE_ROOT])
}

/// Free bytes on the phone. An answer without them is an error.
pub fn free_space(dev: &dyn Device) -> Result<u64> {
    let df = df();
    let kb = parse_df_available_kb(&dev.run(&df)?.check(&df)?.text())?;
    Ok(kb.saturating_mul(1024))
}

/// Free bytes on the phone, or None when its answer does not say.
pub fn free_space_if_told(dev: &dyn Device) -> Result<Option<u64>> {
    let kb = parse_df_available_kb(&dev.run(&df())?.text());
    Ok(kb.ok().map(|kb| kb.saturating_mul(1024)))
}
