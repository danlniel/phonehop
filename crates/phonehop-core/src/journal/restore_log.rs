//! The files an interrupted restore was sending, for the next run (spec §8.5).

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use crate::{Result, private};

/// The paths a restore sends to the phone, one JSON string per line, each line flushed
/// before its file goes out (spec §8.5). Not fsynced: it only has to outlive phonehop.
pub struct RestoreLog {
    file: File,
}

impl RestoreLog {
    pub fn create(path: &Path) -> Result<RestoreLog> {
        if let Some(parent) = path.parent() {
            private::create_dir_all(parent)?;
        }
        Ok(RestoreLog {
            file: private::file_options()
                .create(true)
                .append(true)
                .open(path)?,
        })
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
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for line in BufReader::new(f).lines() {
        if let Ok(p) = serde_json::from_str::<String>(&line?) {
            out.push(p);
        }
    }
    Ok(out)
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
}
