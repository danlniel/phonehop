//! The phone's own tar, both ways: `tar -c` into the backup, and the end of a `tar -x`.

use std::io::Read;

use crate::counting_reader::CountingReader;
use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, SinkStream};
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::check_link_target;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::{Error, Result};

/// An entry's kind for app data: folders, files, links that stay inside; else None + warning.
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

/// Runs `cmd`, a `tar -c`, on the phone and writes its entries into the backup. `accept`
/// says how an entry is stored; None leaves it out. Also says how the command ended and
/// how many bytes the phone sent. A lost phone is always reported as one, whatever the cut
/// stream looked like.
pub fn copy(
    dev: &dyn Device,
    cmd: &Cmd,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
    mut accept: impl FnMut(&tar::Entry<'_, &mut dyn Read>) -> Result<Option<EntryMeta>>,
) -> Result<(CmdOutput, u64)> {
    let mut stream = dev.read_stream(cmd)?;
    let mut received = 0;
    let mut counted = CountingReader {
        inner: &mut *stream,
        progress: &mut |n| received += n,
    };
    let mut copy_all = || -> Result<()> {
        for entry in tar::Archive::new(&mut counted as &mut dyn Read).entries()? {
            let mut entry = entry?;
            let Some(meta) = accept(&entry)? else {
                continue;
            };
            let mut data = CountingReader {
                inner: &mut entry,
                progress: &mut *progress,
            };
            writer.append(&meta, &mut data)?;
        }
        Ok(())
    };
    let copied = copy_all();
    match (copied, stream.finish()) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (Err(e), _) | (Ok(()), Err(e)) => Err(e),
        (Ok(()), Ok(out)) => Ok((out, received)),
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
