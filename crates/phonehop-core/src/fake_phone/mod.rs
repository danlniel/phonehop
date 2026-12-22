//! In-memory phone for tests. Interprets the exact commands phonehop sends.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, STORAGE_ROOT, SinkStream, SourceStream};
use crate::model::phone::{DeviceInfo, RootMode};
use crate::{Error, Result};

mod faults;
mod files;
mod packages;
mod system;

pub use files::{Node, PARTIAL_MTIME};
pub use packages::{FakeApp, apk_dir};
pub use system::FakeWifi;

#[derive(Debug)]
struct State {
    fs: BTreeMap<String, Node>,
    log: Vec<String>,
    free_kb: u64,
    faults: faults::Faults,
    sys: system::SysState,
    pkg: packages::PkgState,
}

#[derive(Debug, Clone)]
pub struct FakeDevice {
    info: DeviceInfo,
    state: Arc<Mutex<State>>,
}

fn release_for(sdk: u32) -> &'static str {
    match sdk {
        28 => "9",
        29 => "10",
        30 => "11",
        31 | 32 => "12",
        33 => "13",
        34 => "14",
        35 => "15",
        _ => "16",
    }
}

impl FakeDevice {
    pub fn android(sdk: u32) -> Self {
        let info = DeviceInfo {
            serial: "FAKE01".into(),
            model: "Pixel 7".into(),
            manufacturer: "Google".into(),
            android_release: release_for(sdk).into(),
            sdk,
            abi: "arm64-v8a".into(),
            root: RootMode::None,
        };
        let d = FakeDevice {
            info,
            state: Arc::new(Mutex::new(State {
                fs: BTreeMap::new(),
                log: Vec::new(),
                free_kb: 50_000_000,
                faults: Default::default(),
                sys: Default::default(),
                pkg: Default::default(),
            })),
        };
        d.put_dir(STORAGE_ROOT, 0);
        d
    }

    pub fn with_root(mut self, mode: RootMode) -> Self {
        self.info.root = mode;
        self
    }

    pub fn with_serial(mut self, serial: &str) -> Self {
        self.info.serial = serial.into();
        self
    }
    pub fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }

    fn out(code: i32, stdout: impl Into<Vec<u8>>, stderr: &str) -> CmdOutput {
        CmdOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn getprop(&self) -> String {
        let i = &self.info;
        format!(
            "[ro.product.model]: [{}]\n[ro.product.manufacturer]: [{}]\n[ro.build.version.release]: [{}]\n[ro.build.version.sdk]: [{}]\n[ro.product.cpu.abi]: [{}]\n",
            i.model, i.manufacturer, i.android_release, i.sdk, i.abi
        )
    }
}

impl Device for FakeDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn run(&self, cmd: &Cmd) -> Result<CmdOutput> {
        self.enter(cmd)?;
        if let Some((code, stderr)) = self.state.lock().unwrap().faults.fail_next_run.take() {
            return Ok(Self::out(code, "", &stderr));
        }
        if cmd.is_root() && self.info.root == RootMode::None {
            return Ok(Self::out(1, "", "su: not found"));
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        if a.starts_with(&["pm", "install-commit"]) {
            self.commit_wait()?;
        }
        let out = match a.as_slice() {
            ["getprop"] => Self::out(0, self.getprop(), ""),
            ["id"] if self.info.root == RootMode::Adbd => {
                Self::out(0, "uid=0(root) gid=0(root)\n", "")
            }
            ["id"] => Self::out(0, "uid=2000(shell) gid=2000(shell)\n", ""),
            // Spike 2026-12-21: API 28 throws for scan_volume but still exits 0; 29/30 untested.
            // `content` reports the error with System.err + printStackTrace, so it lands on stderr.
            ["content", "call", ..] if self.info.sdk < 31 => Self::out(
                0,
                "",
                "Error while accessing provider:media\njava.lang.UnsupportedOperationException: Unsupported call: scan_volume\n",
            ),
            ["content", "call", ..] | ["am", "broadcast", ..] | ["sh", "-c", _] => {
                Self::out(0, "", "")
            }
            _ => match files::run(self, &a)
                .or_else(|| system::run(self, cmd, &a))
                .or_else(|| packages::run(self, cmd, &a))
            {
                Some(o) => o,
                None => Self::out(127, "", "fake: unknown command"),
            },
        };
        Ok(out)
    }

    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>> {
        self.enter_stream(cmd)?;
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        Ok(files::read_stream(self, &a))
    }

    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>> {
        self.enter_stream(cmd)?;
        if cmd.is_root() && self.info.root == RootMode::None {
            return Err(Error::Command {
                cmd: cmd.render(),
                code: 1,
                stderr: "su: not found".into(),
            });
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        if let Some(sink) =
            system::write_stream(self, &a).or_else(|| packages::write_stream(self, &a))
        {
            return Ok(sink);
        }
        Ok(files::write_stream(self, &a))
    }

    fn wait_until_back(&self, _timeout: Duration) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.faults.stays_gone {
            return Err(Error::DeviceGone(self.info.serial.clone()));
        }
        st.faults.gone_for = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::cmd::Cmd;
    use crate::model::phone::RootMode;

    #[test]
    fn getprop_and_id() {
        let d = FakeDevice::android(34);
        let out = d.run(&Cmd::new("getprop")).unwrap().text();
        assert!(out.contains("[ro.build.version.sdk]: [34]"));
        assert!(d.run(&Cmd::new("id")).unwrap().text().contains("uid=2000"));
        let d = FakeDevice::android(34).with_root(RootMode::Adbd);
        assert!(d.run(&Cmd::new("id")).unwrap().text().contains("uid=0"));
    }

    #[test]
    fn root_command_fails_without_root() {
        let d = FakeDevice::android(34);
        assert_ne!(
            d.run(&Cmd::new("ls").args(["-1a", "/data"]).root())
                .unwrap()
                .code,
            0
        );
    }
}
