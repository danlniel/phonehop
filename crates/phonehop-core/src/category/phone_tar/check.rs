//! Did the files that a restore wrote arrive whole? The end of tar says so nearly always, but
//! not on Android 9 and 10 with a full disk, and an emulator once had an empty file with the
//! right date after a restore without any error.

use std::fmt;

use super::copy::is_going_away;
use super::names::name_some;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::{Error, Result};

/// Prints how many bytes each file really has, or `missing`. `wc` alone would only repeat
/// the size that the listing showed.
pub const READ_SIZES_SCRIPT: &str =
    "for f; do if [ -f \"$f\" ]; then cat \"$f\" | wc -c; else echo missing; fi; done";

/// Says for each file below the folder $1 whether it can be opened. In a shell of its own: a
/// `<` that fails may end the shell it is in.
pub const CAN_OPEN_SCRIPT: &str = "cd \"$1\" && shift && for f; do if (: < \"$f\") 2>/dev/null; then echo yes; else echo no; fi; done";

/// Paths per `READ_SIZES_SCRIPT`.
const FILES_PER_COMMAND: usize = 20;

/// Fewer when they are long: Windows takes 32,767 characters for the whole command line of adb.
const MAX_COMMAND_BYTES: usize = 24_000;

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
    let read_sizes = |files: &[(&str, u64)]| {
        let cmd = Cmd::new("sh")
            .args(["-c", READ_SIZES_SCRIPT, "sh"])
            .args(files.iter().map(|(path, _)| format!("{folder}/{path}")));
        if as_root { cmd.root() } else { cmd }
    };
    let mut found = SizeCheck::default();
    let mut rest = doubtful;
    while !rest.is_empty() {
        let mut count = rest.len().min(FILES_PER_COMMAND);
        let mut cmd = read_sizes(&rest[..count]);
        while count > 1 && cmd.render_for(dev.info().root).len() > MAX_COMMAND_BYTES {
            count /= 2;
            cmd = read_sizes(&rest[..count]);
        }
        let (files, later) = rest.split_at(count);
        rest = later;
        let out = dev.run(&cmd)?.check(&cmd)?.text();
        let mut sizes = out.split_inclusive('\n');
        for (path, size) in files {
            // One whole line for each file, unless the phone was lost.
            let there = sizes
                .next()
                .and_then(|line| line.strip_suffix('\n'))
                .ok_or_else(|| Error::DeviceGone(dev.info().serial.clone()))?;
            let there = there.trim().parse::<u64>().ok();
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

/// Which of these files below `folder` the phone cannot open now. No more of them than fit on
/// one command line.
pub fn cannot_open(dev: &dyn Device, folder: &str, files: &[String]) -> Result<Vec<String>> {
    let cmd = Cmd::new("sh")
        .args(["-c", CAN_OPEN_SCRIPT, "sh", folder])
        .args(files);
    let out = dev.run(&cmd)?;
    let gone = || Error::DeviceGone(dev.info().serial.clone());
    let text = out.text();
    let mut answers = text.split_inclusive('\n');
    let mut found = Vec::new();
    if out.code == 0 {
        for file in files {
            // One whole line for each file, unless the phone was lost.
            match answers.next() {
                Some("yes\n") => {}
                Some("no\n") => found.push(file.clone()),
                _ => return Err(gone()),
            }
        }
    }
    // A phone that goes away can open nothing any more.
    if (out.code != 0 || !found.is_empty()) && is_going_away(dev, &out)? {
        return Err(gone());
    }
    out.check(&cmd)?;
    Ok(found)
}

/// Names the first of the `broken` files.
pub fn name_broken(broken: &[BrokenFile]) -> String {
    name_some(&broken.iter().map(BrokenFile::to_string).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::STORAGE_ROOT as R;
    use crate::fake_phone::FakeDevice;

    /// adb before 35.0.1 ends with 0 when it loses the phone, here in the middle of a number.
    #[test]
    fn half_a_number_is_a_lost_phone_and_not_a_broken_file() {
        let dev = FakeDevice::android(34);
        dev.put_file(&format!("{R}/a"), &[1; 3_000], 1);
        let check = || check_sizes(&dev, R, false, &[("a", 3_000)]);
        for bytes in 0.."3000\n".len() {
            dev.cut_next_answer_to("sh -c", bytes, 0);
            let r = check();
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{bytes}: {r:?}");
        }
        assert!(check().unwrap().broken.is_empty());
    }

    #[test]
    fn a_file_the_phone_cannot_open_is_found() {
        let dev = FakeDevice::android(29);
        for name in ["a", "it's b", "c"] {
            dev.put_file(&format!("{R}/DCIM/{name}"), b"1", 1);
        }
        dev.tar_cannot_open(&format!("{R}/DCIM/it's b"));
        let files = ["./DCIM/a", "./DCIM/it's b", "./DCIM/c", "./DCIM/gone"].map(String::from);
        let found = || cannot_open(&dev, R, &files);
        assert_eq!(found().unwrap(), ["./DCIM/it's b", "./DCIM/gone"]);
        // Half an answer, and one from a phone that restarts, say nothing.
        for bytes in 0.."yes\nno\nyes\nno\n".len() {
            dev.cut_next_answer_to("sh -c", bytes, 0);
            let r = found();
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{bytes}: {r:?}");
        }
        dev.lock();
        let r = found();
        assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
    }

    /// The script in a real shell, also for names that need quotes.
    #[cfg(unix)]
    #[test]
    fn a_shell_says_which_files_open() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("it's $a \"b\""), b"1").unwrap();
        std::fs::write(tmp.path().join("empty"), b"").unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", CAN_OPEN_SCRIPT, "sh"])
            .arg(tmp.path())
            .args(["./it's $a \"b\"", "./gone", "./empty", "./gone/x"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "yes\nno\nyes\nno\n");
        assert!(out.stderr.is_empty() && out.status.success(), "{out:?}");
    }

    /// Windows takes 32,767 characters for a whole command line.
    #[test]
    fn very_long_paths_are_checked_in_several_commands() {
        let dev = FakeDevice::android(34);
        let paths: Vec<String> = (10..40)
            .map(|i| format!("{}{i}", "it's/".repeat(700)))
            .collect();
        for path in &paths {
            dev.put_file(&format!("{R}/{path}"), b"1", 1);
        }
        let doubtful: Vec<(&str, u64)> = paths.iter().map(|p| (p.as_str(), 2)).collect();
        let found = check_sizes(&dev, R, false, &doubtful).unwrap();
        let broken: Vec<&str> = found.broken.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(broken, paths);
        let longest = dev.log().iter().map(String::len).max().unwrap();
        assert!(longest < 32_000, "{longest}");
    }
}
