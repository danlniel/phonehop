//! Lists of names from the phone. A name can hold everything but `/` and a NUL byte, so no list
//! is read line by line: see `LIST_NAMES` and `STAT_FORMAT`.

use crate::device::cmd::Cmd;
use crate::device::parse::LIST_NAMES;
use crate::device::{CmdOutput, Device};
use crate::{Error, Result};

/// What the phone answers to `cmd` and the exit code of `cmd`, for an answer that arrived
/// whole. An empty folder shows nothing at all, and a command that failed can still have
/// listed all it could.
pub fn whole_answer(dev: &dyn Device, cmd: Cmd) -> Result<(String, CmdOutput)> {
    let cmd = cmd.end_marked();
    let mut out = dev.run(&cmd)?;
    if let Some((list, code)) = out.end_mark() {
        out.code = code;
        return Ok((list, out));
    }
    // adb before 35.0.1 lost the phone and did not say so.
    if out.code == 0 {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    Err(Error::Command {
        cmd: cmd.render(),
        code: out.code,
        stderr: out.stderr,
    })
}

/// Lists what is directly in a folder, hidden names too. `parse_names` reads the answer.
pub fn list_names(folder: &str) -> Cmd {
    Cmd::new("find").arg(folder).args(LIST_NAMES)
}
