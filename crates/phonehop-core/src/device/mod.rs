use std::io::{Read, Write};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::device::cmd::{Cmd, RootMode};
use crate::{Error, Result};

pub mod adb;
pub mod adb_program;
pub mod cmd;
pub mod parse;
pub mod quote;

pub const STORAGE_ROOT: &str = "/storage/emulated/0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub model: String,
    pub manufacturer: String,
    pub android_release: String,
    pub sdk: u32,
    pub abi: String,
    pub root: RootMode,
}

impl DeviceInfo {
    pub fn rooted(&self) -> bool {
        self.root != RootMode::None
    }
    pub fn display_name(&self) -> String {
        format!("{} {}", self.manufacturer, self.model)
    }
}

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
    fn finish(self: Box<Self>) -> Result<CmdOutput>;
}

pub trait SinkStream: Write + Send {
    fn finish(self: Box<Self>) -> Result<CmdOutput>;
}

pub trait Device: Send + Sync {
    fn info(&self) -> &DeviceInfo;
    /// Short command; stdout and stderr captured.
    fn run(&self, cmd: &Cmd) -> Result<CmdOutput>;
    /// Long-running command whose binary stdout is read as a stream.
    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>>;
    /// Long-running command fed through its stdin.
    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>>;
    /// Block until the same phone is reachable again, or fail with DeviceGone.
    fn wait_until_back(&self, timeout: Duration) -> Result<()>;
}
