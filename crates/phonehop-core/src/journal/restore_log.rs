//! The files an interrupted restore was sending, for the next run (spec §8.5).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{Result, private};

/// What a restore sends to the phone, one JSON value per line, each line flushed before its
/// file goes out (spec §8.5). Not fsynced: it only has to outlive phonehop.
///
/// A line is one of: a new stream into the phone's `tar` (`{"stream": folder}`); a file that
/// goes into it next, with its size and time in the backup (`{"path", "size", "mtime"}`); the
/// phone's clock while it still took data (`{"until": seconds}`). phonehop 0.2 and older wrote
/// only paths, as JSON strings, and skip the other lines.
pub struct RestoreLog {
    file: File,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    File {
        path: String,
        size: u64,
        mtime: u64,
    },
    Stream {
        stream: String,
    },
    Until {
        until: u64,
    },
    /// From phonehop 0.2 and older.
    Path(String),
}

/// One stream into the phone's `tar`, as a restore log keeps it. `tar` writes one file after
/// the other: of the files in a stream that broke, only the one it was writing can be cut
/// short.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoggedStream {
    /// The top-level folder; None in a log of phonehop 0.2 and older, which has no streams.
    pub folder: Option<String>,
    pub files: Vec<LoggedFile>,
    /// The phone still took data at this time of its own clock (seconds).
    pub until: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedFile {
    pub path: String,
    /// Size and time of the file in the backup; None in a log of phonehop 0.2 and older.
    pub size: Option<u64>,
    pub mtime: Option<u64>,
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

    /// A new stream into this top-level folder begins.
    pub fn stream(&mut self, folder: &str) -> Result<()> {
        self.line(&Line::Stream {
            stream: folder.to_string(),
        })
    }

    /// This file goes into the stream next.
    pub fn file(&mut self, path: &str, size: u64, mtime: u64) -> Result<()> {
        self.line(&Line::File {
            path: path.to_string(),
            size,
            mtime,
        })
    }

    /// The phone still took data at this time of its clock.
    pub fn until(&mut self, phone_secs: u64) -> Result<()> {
        self.line(&Line::Until { until: phone_secs })
    }

    /// A stream read from another log, as it was.
    pub fn copy(&mut self, s: &LoggedStream) -> Result<()> {
        if let Some(folder) = &s.folder {
            self.stream(folder)?;
        }
        for f in &s.files {
            match (f.size, f.mtime) {
                (Some(size), Some(mtime)) => self.file(&f.path, size, mtime)?,
                _ => self.line(&Line::Path(f.path.clone()))?,
            }
        }
        match s.until {
            Some(t) => self.until(t),
            None => Ok(()),
        }
    }

    fn line(&mut self, line: &Line) -> Result<()> {
        let mut text = serde_json::to_string(line)?;
        text.push('\n');
        self.file.write_all(text.as_bytes())?;
        self.file.flush()?;
        Ok(())
    }
}

/// The streams in a restore log, oldest first; a line cut off by a crash is skipped.
pub fn read_log(path: &Path) -> Result<Vec<LoggedStream>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut streams: Vec<LoggedStream> = Vec::new();
    // By bytes: a cut line may end in half a letter.
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            continue;
        };
        if let Line::Stream { stream } = line {
            streams.push(LoggedStream {
                folder: Some(stream),
                ..LoggedStream::default()
            });
            continue;
        }
        if streams.is_empty() {
            streams.push(LoggedStream::default());
        }
        let s = streams.last_mut().expect("one was added");
        match line {
            Line::File { path, size, mtime } => s.files.push(LoggedFile {
                path,
                size: Some(size),
                mtime: Some(mtime),
            }),
            Line::Path(path) => s.files.push(LoggedFile {
                path,
                size: None,
                mtime: None,
            }),
            Line::Until { until } => s.until = Some(s.until.map_or(until, |t| t.max(until))),
            Line::Stream { .. } => {}
        }
    }
    Ok(streams)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Journal;

    fn append(path: &Path, bytes: &[u8]) {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    fn paths(streams: &[LoggedStream]) -> Vec<&str> {
        let files = streams.iter().flat_map(|s| &s.files);
        files.map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn a_restore_log_reads_back_and_skips_a_torn_line() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let path = j.log_path("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.stream("DCIM").unwrap();
        log.file("DCIM/a b.jpg", 3, 7).unwrap();
        log.until(100).unwrap();
        log.stream("Download").unwrap();
        log.file("Download/new\nline.txt", 4, 8).unwrap();
        log.until(200).unwrap();
        log.until(150).unwrap();
        append(&path, b"{\"path\":\"Download/cu");
        let streams = read_log(&path).unwrap();
        assert_eq!(
            streams,
            vec![
                LoggedStream {
                    folder: Some("DCIM".into()),
                    files: vec![LoggedFile {
                        path: "DCIM/a b.jpg".into(),
                        size: Some(3),
                        mtime: Some(7),
                    }],
                    until: Some(100),
                },
                LoggedStream {
                    folder: Some("Download".into()),
                    files: vec![LoggedFile {
                        path: "Download/new\nline.txt".into(),
                        size: Some(4),
                        mtime: Some(8),
                    }],
                    until: Some(200),
                },
            ]
        );
        assert!(
            read_log(&tmp.path().join("missing.log"))
                .unwrap()
                .is_empty()
        );
    }

    /// phonehop 0.2 wrote one JSON string per file, nothing else.
    #[test]
    fn an_older_log_is_one_stream_of_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        std::fs::write(&path, "\"DCIM/a.jpg\"\n\"Download/b.pdf\"\n").unwrap();
        let streams = read_log(&path).unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].folder, None);
        assert_eq!(streams[0].until, None);
        assert_eq!(paths(&streams), vec!["DCIM/a.jpg", "Download/b.pdf"]);
        assert!(streams[0].files.iter().all(|f| f.size.is_none()));
        // Copied into a new log, it stays what it was.
        let copy = tmp.path().join("restore-2.log");
        let mut log = RestoreLog::create(&copy).unwrap();
        log.copy(&streams[0]).unwrap();
        assert_eq!(read_log(&copy).unwrap(), streams);
    }

    /// A power cut can stop a write in the middle of a letter.
    #[test]
    fn a_log_cut_in_the_middle_of_a_letter_still_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.file("DCIM/a.jpg", 1, 1).unwrap();
        let cut = "{\"path\":\"DCIM/\u{e4}".as_bytes();
        append(&path, &cut[..cut.len() - 1]);
        assert_eq!(paths(&read_log(&path).unwrap()), vec!["DCIM/a.jpg"]);
        // The next run goes on in the same log: its first line is not glued to the cut one.
        let mut log = RestoreLog::create(&path).unwrap();
        log.file("DCIM/b.jpg", 1, 1).unwrap();
        assert_eq!(
            paths(&read_log(&path).unwrap()),
            vec!["DCIM/a.jpg", "DCIM/b.jpg"]
        );
    }
}
