//! Did the files that a restore wrote arrive whole? The end of tar says so nearly always, but
//! not on Android 9 and 10 with a full disk, and an emulator once had an empty file with the
//! right date after a restore without any error.

use std::fmt;

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::{Error, Result};

/// Prints how many bytes each file really has, or `missing`. `wc` alone would only repeat
/// the size that the listing showed.
pub const READ_SIZES_SCRIPT: &str =
    "for f; do if [ -f \"$f\" ]; then cat \"$f\" | wc -c; else echo missing; fi; done";

/// Paths per `READ_SIZES_SCRIPT`: they all have to fit in one command.
const FILES_PER_COMMAND: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenFile {
    pub path: String,
    size: u64,
    /// None: it is missing.
    there: Option<u64>,
}

impl fmt::Display for BrokenFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.there {
            Some(there) => write!(f, "{} ({there} of {} bytes)", self.path, self.size),
            None => write!(f, "{} (missing)", self.path),
        }
    }
}

#[derive(Debug, Default)]
pub struct SizeCheck {
    pub broken: Vec<BrokenFile>,
    /// Files that are larger than they were sent. No failed write does that: something on the
    /// phone uses them already.
    pub grown: Vec<String>,
}

/// Reads the files in `folder` whose size (the number) is not what a listing showed: that can
/// be old, and it cannot show every name.
pub fn check_sizes(
    dev: &dyn Device,
    folder: &str,
    as_root: bool,
    doubtful: &[(&str, u64)],
) -> Result<SizeCheck> {
    let mut found = SizeCheck::default();
    for files in doubtful.chunks(FILES_PER_COMMAND) {
        let mut cmd = Cmd::new("sh")
            .args(["-c", READ_SIZES_SCRIPT, "sh"])
            .args(files.iter().map(|(path, _)| format!("{folder}/{path}")));
        if as_root {
            cmd = cmd.root();
        }
        let out = dev.run(&cmd)?.check(&cmd)?.text();
        let mut sizes = out.lines().map(str::trim);
        for (path, size) in files {
            // One line for each file, unless the phone was lost.
            let there = sizes
                .next()
                .ok_or_else(|| Error::DeviceGone(dev.info().serial.clone()))?;
            let there = there.parse::<u64>().ok();
            let path = path.to_string();
            match there {
                Some(there) if there > *size => found.grown.push(path),
                Some(there) if there == *size => {}
                _ => found.broken.push(BrokenFile {
                    path,
                    size: *size,
                    there,
                }),
            }
        }
    }
    Ok(found)
}

/// Names the first of the `broken` files.
pub fn name_broken(broken: &[BrokenFile]) -> String {
    const NAMED: usize = 5;
    let named: Vec<String> = broken
        .iter()
        .take(NAMED)
        .map(BrokenFile::to_string)
        .collect();
    let mut names = named.join(", ");
    if broken.len() > NAMED {
        names.push_str(&format!(" and {} more", broken.len() - NAMED));
    }
    names
}
