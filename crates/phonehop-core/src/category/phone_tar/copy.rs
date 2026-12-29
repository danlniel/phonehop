//! Reads the phone's `tar -c` into the backup.

use std::io::{self, Read};

use crate::counting_reader::CountingReader;
use crate::device::cmd::Cmd;
use crate::device::framework::is_usable;
use crate::device::{CmdOutput, Device};
use crate::error::one_line;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::tar_entry::EntryMeta;
use crate::{Error, Result};

/// The stream of a `tar -c` on the phone.
struct Incoming<'a> {
    stream: &'a mut dyn Read,
    received: u64,
    /// The phone sends nothing more.
    ended: bool,
}

impl Read for Incoming<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.stream.read(buf)?;
        self.received += n as u64;
        self.ended |= n == 0 && !buf.is_empty();
        Ok(n)
    }
}

impl Incoming<'_> {
    /// Call it after the last entry. An archive ends with two blocks of zeros, and the `tar`
    /// crate takes the first one, or no more bytes at all, for the end. Only the second
    /// block says that the phone's tar came to its end.
    fn reads_end_mark(&mut self) -> io::Result<bool> {
        let mut block = Vec::new();
        self.by_ref().take(512).read_to_end(&mut block)?;
        let whole = block.len() == 512 && block.iter().all(|b| *b == 0);
        io::copy(self, &mut io::sink())?;
        Ok(whole)
    }
}

/// What to do with the rest of a stream whose archive broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterBreak {
    /// Read it to its end, for what tar says about it.
    ReadOn,
    /// Give it up at once: a folder's worth of data would pass without any progress, and
    /// without a look at the user's word to stop.
    GiveUp,
}

/// What came of a `tar -c` on the phone.
pub struct Copied {
    /// Bytes the phone sent.
    pub received: u64,
    /// Files, as tar names them, that must be left out for an archive that can be read: see
    /// `sends_a_header_first`.
    pub unopened: Vec<String>,
    /// It ended at a link to a long name: only on Android 9 and 10.
    pub stopped_at_link: bool,
    /// What tar said on stderr; empty when the phone gave no answer.
    pub said: String,
    /// The archive cannot be read from some place on, while data still came: on Android 9 and
    /// 10 after a file that tar could not open.
    pub broke: bool,
    /// It failed where the entries were written to: nothing more can be written there.
    pub not_written: bool,
    /// How the command ended. Ok also when tar could not read some files, and names them.
    pub end: Result<CmdOutput>,
}

/// On Android 9 and 10 tar sends the header of a file, then opens it. When it cannot, no data
/// follows, and whatever comes next would be taken for the data of this file.
pub fn sends_a_header_first(dev: &dyn Device) -> bool {
    dev.info().sdk < 30
}

/// The files that tar says it could not open. None when it names one that cannot be told from
/// the rest of the message, like a name with a line break.
fn unopened(stderr: &str) -> Option<Vec<String>> {
    const SAYS: &str = "can't open '";
    let names = stderr.lines().filter_map(|line| {
        let (_, rest) = line.split_once(SAYS)?;
        rest.rsplit_once("': ").map(|(name, _)| name.to_string())
    });
    let names: Vec<String> = names.collect();
    (names.len() == stderr.matches(SAYS).count()).then_some(names)
}

/// The files and folders below `./` that tar says it could not read. None like `unopened`.
pub fn unread(stderr: &str) -> Option<Vec<String>> {
    let not_entered = stderr.lines().filter_map(|line| {
        let said = line.strip_prefix("tar: ")?;
        let said = said.strip_prefix("No ").unwrap_or(said); // Android 9
        said.starts_with("./")
            .then(|| Some(said.rsplit_once(": ")?.0.to_string()))
    });
    let mut names = unopened(stderr)?;
    names.extend(not_entered.collect::<Option<Vec<_>>>()?);
    Some(names)
}

/// What the shared storage says while it stops, from Android 11 on.
const STORAGE_STOPPED: &str = "Transport endpoint is not connected";

/// Did a command only fail because the phone restarts? Android ends the storage and tar
/// before adb, and the storage alone may be back before anybody can look.
pub fn is_going_away(dev: &dyn Device, out: &CmdOutput) -> Result<bool> {
    Ok(out.stderr.contains(STORAGE_STOPPED) || !is_usable(dev)?)
}

/// Tar never ends with 0 when it complains. adb before 35.0.1 does, when it loses the phone
/// after the last byte.
fn with_true_code(mut out: CmdOutput) -> CmdOutput {
    if out.code == 0 && out.stderr.lines().any(|line| line.starts_with("tar: ")) {
        out.code = 1;
    }
    out
}

/// Where an entry went wrong: in reading it from the phone, or where it was written to.
pub enum EntryError {
    Read(Error),
    Write(Error),
}

/// Runs `cmd`, a `tar -c`, on the phone and writes its entries into the backup. `accept`
/// says how an entry is stored; None leaves it out.
pub fn copy(
    dev: &dyn Device,
    cmd: &Cmd,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
    mut accept: impl FnMut(&tar::Entry<'_, &mut dyn Read>) -> Result<Option<EntryMeta>>,
) -> Copied {
    read_entries(dev, cmd, AfterBreak::ReadOn, |entry| {
        let Some(meta) = accept(entry).map_err(EntryError::Read)? else {
            return Ok(());
        };
        let mut data = CountingReader {
            inner: entry,
            progress: &mut *progress,
        };
        writer.append(&meta, &mut data).map_err(EntryError::Write)
    })
}

/// Runs `cmd`, a `tar -c`, on the phone and hands each entry to `each`: into a backup, or
/// in a transfer to the other phone.
///
/// The archive counts only when it is whole. adb before 35.0.1 ends with 0 when it loses the
/// phone, so an archive that just stops is a lost phone, too. A tar that found nothing, not
/// even the folder, has failed. What went wrong where an entry was written is not the
/// phone's fault.
pub fn read_entries(
    dev: &dyn Device,
    cmd: &Cmd,
    after_break: AfterBreak,
    mut each: impl FnMut(&mut tar::Entry<'_, &mut dyn Read>) -> std::result::Result<(), EntryError>,
) -> Copied {
    let mut stream = match dev.read_stream(cmd) {
        Ok(stream) => stream,
        Err(e) => {
            return Copied {
                received: 0,
                unopened: Vec::new(),
                stopped_at_link: false,
                said: String::new(),
                broke: false,
                not_written: false,
                end: Err(e),
            };
        }
    };
    let mut incoming = Incoming {
        stream: &mut stream,
        received: 0,
        ended: false,
    };
    let mut entries = 0u64;
    let mut not_written = false;
    let mut copy_all = || -> Result<bool> {
        for entry in tar::Archive::new(&mut incoming as &mut dyn Read).entries()? {
            let mut entry = entry?;
            entries += 1;
            match each(&mut entry) {
                Ok(()) => {}
                Err(EntryError::Read(e)) => return Err(e),
                Err(EntryError::Write(e)) => {
                    not_written = true;
                    return Err(e);
                }
            }
        }
        Ok(incoming.reads_end_mark()?)
    };
    let copied = copy_all();
    let (received, ended) = (incoming.received, incoming.ended);
    // A stream that ends within an entry is the phone's fault, whoever noticed it.
    let not_written = not_written && !ended;
    let broke = copied.is_err() && !ended && !not_written;
    let give_up = broke && after_break == AfterBreak::GiveUp;
    if broke && !give_up && sends_a_header_first(dev) {
        // To the end of the stream, for what tar says about it.
        let _ = io::copy(&mut incoming, &mut io::sink());
    }
    // Nothing more is needed: adb would read the rest of the phone's stream all
    // the same.
    let closed = if not_written || give_up {
        stream.abandon()
    } else {
        stream.finish()
    };
    let said = closed
        .as_ref()
        .map_or_else(|_| String::new(), |o| o.stderr.clone());
    let finished = closed.map(with_true_code).and_then(|out| {
        // What a phone that goes away could not read is not lost.
        if out.code != 0 && !not_written && is_going_away(dev, &out)? {
            Err(Error::DeviceGone(dev.info().serial.clone()))
        } else {
            Ok(out)
        }
    });
    let unopened = match &finished {
        Ok(out) if out.code != 0 && sends_a_header_first(dev) => unopened(&out.stderr),
        _ => Some(Vec::new()),
    };
    let mut stopped_at_link = false;
    let garbled = |files: &str| {
        Error::Phone(format!(
            "tar on Android 9 and 10 sends a broken archive when it cannot open a file, and it could not open {files}"
        ))
    };
    let end = match (copied, finished) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (_, Ok(out)) if unopened.is_none() && !not_written => {
            Err(garbled(&format!("one of them: {}", one_line(&out.stderr))))
        }
        (_, Ok(_)) if unopened.as_ref().is_some_and(|u| !u.is_empty()) && !not_written => {
            Err(garbled(
                &unopened
                    .iter()
                    .flatten()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            ))
        }
        // The stream went on: our own error, or something that is no archive.
        (Err(e), _) if !ended => Err(e),
        (_, Err(e)) => Err(e),
        (Ok(true), Ok(out)) => judge(cmd, out, entries),
        (_, Ok(out)) if out.code == 0 => Err(Error::DeviceGone(dev.info().serial.clone())),
        (_, Ok(out)) if sends_a_header_first(dev) && out.stderr.contains("' > 100 bytes") => {
            stopped_at_link = true;
            Err(Error::Phone(format!(
                "tar on Android 9 and 10 cannot store a link to a name of 100 bytes or more, and stops there: {}",
                one_line(&out.stderr)
            )))
        }
        (_, Ok(out)) => Err(failed(cmd, out)),
    };
    Copied {
        received,
        unopened: unopened.unwrap_or_default(),
        stopped_at_link,
        said,
        broke,
        not_written,
        end,
    }
}

/// The exit code of a tar that sent a whole archive.
fn judge(cmd: &Cmd, out: CmdOutput, entries: u64) -> Result<CmdOutput> {
    let names_files = !out.stderr.trim().is_empty();
    if out.code == 0 || (entries > 0 && names_files) {
        Ok(out)
    } else {
        Err(failed(cmd, out))
    }
}

fn failed(cmd: &Cmd, out: CmdOutput) -> Error {
    let said = out.stderr.trim();
    Error::Command {
        cmd: cmd.render(),
        code: out.code,
        stderr: if said.is_empty() {
            "it stopped before its end".into()
        } else {
            said.into()
        },
    }
}
