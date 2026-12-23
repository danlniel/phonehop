//! The files an interrupted restore was sending, for the next run (spec §8.5).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::{Result, private};

/// The paths a restore sends to the phone, one JSON string per line, each line flushed
/// before its file goes out (spec §8.5). Not fsynced: it only has to outlive phonehop.
pub struct RestoreLog {
    file: File,
}

impl RestoreLog {
    /// A new log, or more lines for one an earlier run left, perhaps with a cut last line.
    pub fn create(path: &Path) -> Result<RestoreLog> {
        if let Some(parent) = path.parent() {
            private::create_dir_all(parent)?;
        }
        let mut file = private::file_options()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        if file.seek(SeekFrom::End(0))? > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0u8];
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        Ok(RestoreLog { file })
    }

    pub fn append(&mut self, rel: &str) -> Result<()> {
        let mut line = serde_json::to_string(rel)?;
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.file.flush()?;
        Ok(())
    }
}

/// The paths in a restore log; a line cut off by a crash is skipped.
pub fn read_log(path: &Path) -> Result<Vec<String>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    // By bytes: a cut line may end in half a letter.
    let lines = bytes.split(|b| *b == b'\n');
    Ok(lines
        .filter_map(|line| serde_json::from_slice::<String>(line).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Journal;

    #[test]
    fn a_restore_log_reads_back_and_skips_a_torn_line() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let path = j.log_path("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.append("DCIM/a b.jpg").unwrap();
        log.append("Download/new\nline.txt").unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\"DCIM/cu")
            .unwrap();
        assert_eq!(
            read_log(&path).unwrap(),
            vec![
                "DCIM/a b.jpg".to_string(),
                "Download/new\nline.txt".to_string()
            ]
        );
        assert!(
            read_log(&tmp.path().join("missing.log"))
                .unwrap()
                .is_empty()
        );
    }

    /// A power cut can stop a write in the middle of a letter.
    #[test]
    fn a_log_cut_in_the_middle_of_a_letter_still_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.append("DCIM/a.jpg").unwrap();
        let cut = "\"DCIM/\u{e4}".as_bytes();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&cut[..cut.len() - 1])
            .unwrap();
        assert_eq!(read_log(&path).unwrap(), vec!["DCIM/a.jpg".to_string()]);
        // The next run goes on in the same log: its first path is not glued to the cut line.
        let mut log = RestoreLog::create(&path).unwrap();
        log.append("DCIM/b.jpg").unwrap();
        assert_eq!(
            read_log(&path).unwrap(),
            vec!["DCIM/a.jpg".to_string(), "DCIM/b.jpg".to_string()]
        );
    }
}
