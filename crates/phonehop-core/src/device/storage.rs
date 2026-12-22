//! Free space in the phone's shared storage.

use crate::Result;
use crate::device::cmd::Cmd;
use crate::device::parse::parse_df_available_kb;
use crate::device::{Device, STORAGE_ROOT};

/// Space a restore leaves free on the phone: Android slows down and apps fail when storage
/// is nearly full, and folders and file system overhead are not counted per file.
pub const RESTORE_RESERVE_BYTES: u64 = 100 * 1024 * 1024;

/// A path in shared storage as the phone compares it: two paths with the same key are the
/// same file there. Before Android 11 only the letters a to z are folded.
pub fn storage_key(path: &str, sdk: u32) -> String {
    if sdk < 30 {
        path.to_ascii_lowercase()
    } else {
        path.to_lowercase()
    }
}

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

#[cfg(test)]
mod tests {
    use super::storage_key;

    #[test]
    fn names_compare_as_on_the_phone() {
        for sdk in [28, 29, 30, 37] {
            assert_eq!(storage_key("DCIM/A.JPG", sdk), "dcim/a.jpg");
        }
        assert_eq!(storage_key("DCIM/Ä.JPG", 29), "dcim/Ä.jpg");
        assert_eq!(storage_key("DCIM/Ä.JPG", 30), "dcim/ä.jpg");
    }
}
