use std::io::{Read, Write};
use std::time::Duration;

use crate::device::cmd::Cmd;
use crate::model::phone::{DeviceInfo, RootMode};
use crate::{Error, Result};

pub mod adb;
pub mod adb_program;
pub mod app_ops;
pub mod clock;
pub mod cmd;
pub mod framework;
pub mod helper_process;
pub mod listing;
pub mod packages;
pub mod parse;
pub mod quote;
pub mod root_shell;
pub mod settings;
pub mod storage;

pub const STORAGE_ROOT: &str = "/storage/emulated/0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl CmdOutput {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).replace('\r', "")
    }
    /// The answer as the phone gave it, for names: one can hold a `\r`. adb on Windows writes a
    /// `\r` before each line break, also before the one that phonehop's own commands end with.
    pub fn exact_text(&self) -> String {
        let text = String::from_utf8_lossy(&self.stdout);
        match text.ends_with("\r\n") {
            true => text.replace("\r\n", "\n"),
            false => text.into_owned(),
        }
    }
    /// The phone said that a `Cmd::confirmed` command ended well.
    pub fn is_confirmed(&self) -> bool {
        self.code == 0 && self.text().trim_end().ends_with(cmd::CONFIRMATION)
    }
    /// The answer to a `Cmd::end_marked` command without its end mark, and the command's exit
    /// code; None when the answer was cut off before the mark.
    pub fn end_mark(&self) -> Option<(String, i32)> {
        let text = self.exact_text();
        let body = text.strip_suffix('\n')?;
        let (before, last) = match body.rfind(['\n', '\0']) {
            Some(at) => body.split_at(at + 1),
            None => ("", body),
        };
        let code = last
            .strip_prefix(cmd::END_MARK)?
            .strip_prefix(' ')?
            .parse()
            .ok()?;
        Some((before.to_string(), code))
    }
    pub fn check(self, cmd: &Cmd) -> Result<CmdOutput> {
        if self.code == 0 {
            Ok(self)
        } else {
            Err(Error::Command {
                cmd: cmd.render(),
                code: self.code,
                stderr: self.stderr,
            })
        }
    }
}

pub trait SourceStream: Read + Send {
    /// Waits for the command's end and gives its true exit code, also of a slow but whole
    /// stream.
    fn finish(self: Box<Self>) -> Result<CmdOutput>;
    /// Ends the stream early, because what it was read into failed. adb reads a phone's
    /// stream to its end even when nobody reads on, so it is stopped after a short wait; a
    /// phone that went away just then is still named.
    fn abandon(self: Box<Self>) -> Result<CmdOutput>;
}

pub trait SinkStream: Write + Send {
    fn finish(self: Box<Self>) -> Result<CmdOutput>;
}

pub trait Device: Send + Sync {
    fn info(&self) -> &DeviceInfo;
    /// Short command; stdout and stderr captured.
    fn run(&self, cmd: &Cmd) -> Result<CmdOutput>;
    /// A short command that may take longer than it is worth waiting for: given up after
    /// `limit`, with `None`. It may still run on the phone then. A phone that is gone by then
    /// is `DeviceGone`, as in `run`.
    fn run_within(&self, cmd: &Cmd, limit: Duration) -> Result<Option<CmdOutput>>;
    /// Long-running command whose binary stdout is read as a stream.
    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>>;
    /// Long-running command fed through its stdin.
    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>>;
    /// Does the phone give root this way? Its user may have to allow it on the screen, so a
    /// question that nobody answers counts as no after some seconds.
    fn root_answers(&self, how: RootMode) -> Result<bool>;
    /// Block until the same phone is reachable again, or fail with DeviceGone.
    fn wait_until_back(&self, timeout: Duration) -> Result<()>;
}
