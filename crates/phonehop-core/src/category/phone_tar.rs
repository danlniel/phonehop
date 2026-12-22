//! The phone's own tar, both ways: `tar -c` into the backup, and the end of a `tar -x`.

use std::io::{self, Read};

use crate::counting_reader::CountingReader;
use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, SinkStream};
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::check_link_target;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::{Error, Result};

/// What an entry from the phone is stored as. None, with a warning, for what no backup holds:
/// links out of their folder, and special files.
pub fn entry_kind<R: Read>(
    e: &tar::Entry<'_, R>,
    rel: &str,
    warnings: &mut Vec<String>,
) -> Result<Option<EntryKind>> {
    Ok(match e.header().entry_type() {
        tar::EntryType::Directory => Some(EntryKind::Dir),
        tar::EntryType::Regular | tar::EntryType::Continuous => {
            Some(EntryKind::File { size: e.size() })
        }
        tar::EntryType::Symlink => {
            let target = e
                .link_name()?
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if check_link_target(rel, &target).is_err() {
                warnings.push(format!("skipped link pointing outside: {rel} -> {target}"));
                None
            } else {
                Some(EntryKind::Symlink { target })
            }
        }
        other => {
            warnings.push(format!("skipped special file {rel} ({other:?})"));
            None
        }
    })
}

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

/// What came of a `tar -c` on the phone.
pub struct Copied {
    /// Bytes the phone sent.
    pub received: u64,
    /// How the command ended. Ok also when tar could not read some files, and names them.
    pub end: Result<CmdOutput>,
}

/// Runs `cmd`, a `tar -c`, on the phone and writes its entries into the backup. `accept`
/// says how an entry is stored; None leaves it out.
///
/// The archive counts only when it is whole. adb before 35.0.1 ends with 0 when it loses the
/// phone, so an archive that just stops is a lost phone, too. A tar that found nothing, not
/// even the folder, has failed.
pub fn copy(
    dev: &dyn Device,
    cmd: &Cmd,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
    mut accept: impl FnMut(&tar::Entry<'_, &mut dyn Read>) -> Result<Option<EntryMeta>>,
) -> Copied {
    let mut stream = match dev.read_stream(cmd) {
        Ok(stream) => stream,
        Err(e) => {
            return Copied {
                received: 0,
                end: Err(e),
            };
        }
    };
    let mut incoming = Incoming {
        stream: &mut *stream,
        received: 0,
        ended: false,
    };
    let mut entries = 0u64;
    let mut copy_all = || -> Result<bool> {
        for entry in tar::Archive::new(&mut incoming as &mut dyn Read).entries()? {
            let mut entry = entry?;
            entries += 1;
            let Some(meta) = accept(&entry)? else {
                continue;
            };
            let mut data = CountingReader {
                inner: &mut entry,
                progress: &mut *progress,
            };
            writer.append(&meta, &mut data)?;
        }
        Ok(incoming.reads_end_mark()?)
    };
    let copied = copy_all();
    let (received, ended) = (incoming.received, incoming.ended);
    let end = match (copied, stream.finish()) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        // The stream went on: our own error, or something that is no archive.
        (Err(e), _) if !ended => Err(e),
        (_, Err(e)) => Err(e),
        (Ok(true), Ok(out)) => judge(cmd, out, entries),
        (_, Ok(out)) if out.code == 0 => Err(Error::DeviceGone(dev.info().serial.clone())),
        (_, Ok(out)) => Err(failed(cmd, out)),
    };
    Copied { received, end }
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

/// Ends a `tar -x` when everything is `sent`, or when sending failed. The phone's own
/// answer says more than our failed write: a lost phone or a full disk both reach us as a
/// broken pipe first. `cmd` names the command in the error.
pub fn end_extract(sent: Result<()>, sink: Box<dyn SinkStream>, cmd: String) -> Result<()> {
    match (sent, sink.finish()) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (sent, Ok(out))
            if out.code != 0 && sent.as_ref().err().is_none_or(Error::is_broken_pipe) =>
        {
            Err(Error::Command {
                cmd,
                code: out.code,
                stderr: out.stderr,
            })
        }
        (Err(e), _) | (Ok(()), Err(e)) => Err(e),
        (Ok(()), Ok(_)) => Ok(()),
    }
}
