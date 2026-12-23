//! The files an interrupted restore was sending, for the next run (spec §8.5).

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::journal::Journal;
use crate::model::category::item_folder;
use crate::{Result, private};

/// What a restore sends to the phone, one JSON value per line, each line flushed before its
/// file goes out (spec §8.5). Not fsynced: it only has to outlive phonehop.
///
/// A line is one of: a new stream into the phone's `tar`, with the phone's time when it began
/// (`{"stream": folder, "from": seconds}`); a file that
/// goes into it next, with its size and time in the backup and, when it takes the place of a
/// file the phone had, that file's size and time (`{"path", "size", "mtime", "was"}`); the
/// phone's clock while it still took data (`{"until": seconds}`); the end of a stream in which
/// every file arrived whole (`{"whole": true}`). phonehop 0.2 and older wrote only paths, as
/// JSON strings, and skip the other lines.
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        was: Option<(u64, u64)>,
    },
    Stream {
        stream: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<u64>,
    },
    Until {
        until: u64,
    },
    Whole {
        whole: bool,
    },
    /// From phonehop 0.2 and older.
    Path(String),
}

/// One stream into the phone's `tar`, as a restore log keeps it. `tar` writes one file after
/// the other: of the files in a stream that broke, only the one it was writing can be cut
/// short.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoggedStream {
    /// The folder of one item, such as `DCIM`; None in a log of phonehop 0.2 and older, which has no streams.
    pub folder: Option<String>,
    pub files: Vec<LoggedFile>,
    /// The phone's time when it began.
    pub from: Option<u64>,
    /// The phone still took data at this time of its own clock (seconds).
    pub until: Option<u64>,
    /// Every file of it arrived whole: nothing of it is cut short.
    pub whole: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedFile {
    pub path: String,
    /// Size and time of the file in the backup; None in a log of phonehop 0.2 and older.
    pub size: Option<u64>,
    pub mtime: Option<u64>,
    /// Size and time of the file of the phone it was to replace.
    pub was: Option<(u64, u64)>,
}

impl RestoreLog {
    /// A new log and its name, which no other log has. Two restores that begin in the same
    /// second must not share one: the first to end deletes it, and with it what the other one
    /// left cut short.
    pub fn start(journal: &Journal, stem: &str) -> Result<(RestoreLog, String)> {
        let mut name = format!("{stem}.log");
        let mut more = 1;
        loop {
            let path = journal.log_path(&name);
            if let Some(parent) = path.parent() {
                private::create_dir_all(parent)?;
            }
            let made = private::file_options()
                .create_new(true)
                .append(true)
                .open(&path);
            match made {
                Ok(file) => return Ok((RestoreLog { file }, name)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    more += 1;
                    name = format!("{stem}-{more}.log");
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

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

    /// A new stream into this folder begins, at this time of the phone's clock.
    pub fn stream(&mut self, folder: &str, from: Option<u64>) -> Result<()> {
        self.line(&Line::Stream {
            stream: folder.to_string(),
            from,
        })
    }

    /// Every file of the stream arrived whole.
    pub fn whole(&mut self) -> Result<()> {
        self.line(&Line::Whole { whole: true })
    }

    /// This file goes into the stream next.
    pub fn file(
        &mut self,
        path: &str,
        size: u64,
        mtime: u64,
        was: Option<(u64, u64)>,
    ) -> Result<()> {
        self.line(&Line::File {
            path: path.to_string(),
            size,
            mtime,
            was,
        })
    }

    /// The phone still took data at this time of its clock.
    pub fn until(&mut self, phone_secs: u64) -> Result<()> {
        self.line(&Line::Until { until: phone_secs })
    }

    /// A stream read from another log, as it was. One of an older log gets a mark of its
    /// own too, or it would run into the stream before it.
    pub fn copy(&mut self, s: &LoggedStream) -> Result<()> {
        let first = s.files.first().map(|f| item_folder(&f.path));
        if let Some(folder) = s.folder.as_deref().or(first) {
            self.stream(folder, s.from)?;
        }
        for f in &s.files {
            match (f.size, f.mtime) {
                (Some(size), Some(mtime)) => self.file(&f.path, size, mtime, f.was)?,
                _ => self.line(&Line::Path(f.path.clone()))?,
            }
        }
        if let Some(t) = s.until {
            self.until(t)?;
        }
        match s.whole {
            true => self.whole(),
            false => Ok(()),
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

/// The streams in a restore log, oldest first; a line cut off by a crash is skipped. A log of
/// phonehop 0.2 has no marks: its folders, one after the other, are its streams.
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
        if let Line::Stream { stream, from } = line {
            streams.push(LoggedStream {
                folder: Some(stream),
                from,
                ..LoggedStream::default()
            });
            continue;
        }
        if streams.is_empty() {
            streams.push(LoggedStream::default());
        }
        let s = streams.last_mut().expect("one was added");
        match line {
            Line::File {
                path,
                size,
                mtime,
                was,
            } => s.files.push(LoggedFile {
                path,
                size: Some(size),
                mtime: Some(mtime),
                was,
            }),
            Line::Path(path) => {
                let other_folder = s.folder.is_none()
                    && s.files
                        .last()
                        .is_some_and(|f| item_folder(&f.path) != item_folder(&path));
                let file = LoggedFile {
                    path,
                    size: None,
                    mtime: None,
                    was: None,
                };
                if other_folder {
                    streams.push(LoggedStream {
                        files: vec![file],
                        ..LoggedStream::default()
                    });
                } else {
                    s.files.push(file);
                }
            }
            Line::Until { until } => s.until = Some(s.until.map_or(until, |t| t.max(until))),
            Line::Whole { whole } => s.whole |= whole,
            Line::Stream { .. } => {}
        }
    }
    Ok(streams)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn append(path: &Path, bytes: &[u8]) {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }

    #[test]
    fn two_restores_in_one_second_have_logs_of_their_own() {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        let (mut first, a) = RestoreLog::start(&journal, "restore-1-2").unwrap();
        let (mut second, b) = RestoreLog::start(&journal, "restore-1-2").unwrap();
        assert_ne!(a, b);
        first.file("DCIM/a.jpg", 1, 1, None).unwrap();
        second.file("DCIM/b.jpg", 1, 1, None).unwrap();
        std::fs::remove_file(journal.log_path(&a)).unwrap();
        let left = read_log(&journal.log_path(&b)).unwrap();
        assert_eq!(paths(&left), ["DCIM/b.jpg"]);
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
        log.stream("DCIM", None).unwrap();
        log.file("DCIM/a b.jpg", 3, 7, None).unwrap();
        log.until(100).unwrap();
        log.stream("Download", None).unwrap();
        log.file("Download/new\nline.txt", 4, 8, None).unwrap();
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
                        was: None,
                    }],
                    until: Some(100),
                    ..LoggedStream::default()
                },
                LoggedStream {
                    folder: Some("Download".into()),
                    files: vec![LoggedFile {
                        path: "Download/new\nline.txt".into(),
                        size: Some(4),
                        mtime: Some(8),
                        was: None,
                    }],
                    until: Some(200),
                    ..LoggedStream::default()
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
    fn an_older_log_has_paths_only() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        std::fs::write(&path, "\"DCIM/a.jpg\"\n\"DCIM/b.jpg\"\n").unwrap();
        let streams = read_log(&path).unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!((&streams[0].folder, streams[0].until), (&None, None));
        assert_eq!(paths(&streams), vec!["DCIM/a.jpg", "DCIM/b.jpg"]);
        let files = &streams[0].files;
        assert!(
            files
                .iter()
                .all(|f| (f.size, f.mtime, f.was) == (None, None, None))
        );
        // Copied into a new log, its files stay what they were.
        let copy = tmp.path().join("restore-2.log");
        let mut log = RestoreLog::create(&copy).unwrap();
        log.copy(&streams[0]).unwrap();
        assert_eq!(read_log(&copy).unwrap()[0].files, streams[0].files);
    }

    /// A file that took the place of one the phone had says what that one was.
    #[test]
    fn a_file_that_replaces_another_says_what_it_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.stream("DCIM", None).unwrap();
        log.file("DCIM/a.jpg", 3, 7, Some((1, 2))).unwrap();
        log.file("DCIM/b.jpg", 3, 7, None).unwrap();
        let s = &read_log(&path).unwrap()[0];
        assert_eq!((s.files[0].was, s.files[1].was), (Some((1, 2)), None));
    }

    /// phonehop 0.2 logged the folders one after the other: each is a stream of its own.
    #[test]
    fn an_older_log_is_split_by_folder_and_stays_split_when_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        std::fs::write(&path, "\"DCIM/a\"\n\"DCIM/b\"\n\"Download/c\"\n").unwrap();
        let streams = read_log(&path).unwrap();
        let tops: Vec<Vec<&str>> = streams
            .iter()
            .map(|s| s.files.iter().map(|f| f.path.as_str()).collect())
            .collect();
        assert_eq!(tops, vec![vec!["DCIM/a", "DCIM/b"], vec!["Download/c"]]);
        // After a stream of DCIM, as in a log of what was left: each stays a stream of its own.
        let copy = tmp.path().join("restore-2.log");
        let mut log = RestoreLog::create(&copy).unwrap();
        log.stream("DCIM", None).unwrap();
        log.file("DCIM/x", 1, 1, None).unwrap();
        for s in &streams {
            log.copy(s).unwrap();
        }
        let again = read_log(&copy).unwrap();
        let sizes: Vec<usize> = again.iter().map(|s| s.files.len()).collect();
        assert_eq!(sizes, [1, 2, 1], "{again:?}");
    }

    /// A power cut can stop a write in the middle of a letter.
    #[test]
    fn a_log_cut_in_the_middle_of_a_letter_still_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("restore-1.log");
        let mut log = RestoreLog::create(&path).unwrap();
        log.file("DCIM/a.jpg", 1, 1, None).unwrap();
        let cut = "{\"path\":\"DCIM/\u{e4}".as_bytes();
        append(&path, &cut[..cut.len() - 1]);
        assert_eq!(paths(&read_log(&path).unwrap()), vec!["DCIM/a.jpg"]);
        // The next run goes on in the same log: its first line is not glued to the cut one.
        let mut log = RestoreLog::create(&path).unwrap();
        log.file("DCIM/b.jpg", 1, 1, None).unwrap();
        assert_eq!(
            paths(&read_log(&path).unwrap()),
            vec!["DCIM/a.jpg", "DCIM/b.jpg"]
        );
    }
}
