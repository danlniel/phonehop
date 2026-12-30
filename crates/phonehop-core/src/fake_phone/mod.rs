//! In-memory phone for tests. Interprets the exact commands phonehop sends.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::device::cmd::{CONFIRMATION, Cmd, END_MARK};
use crate::device::parse::LIST_NAMES;
use crate::device::{CmdOutput, Device, STORAGE_ROOT, SinkStream, SourceStream};
use crate::model::phone::{DeviceInfo, RootMode};
use crate::{Error, Result};

mod faults;
mod files;
mod helper;
mod packages;
#[cfg(unix)]
mod program;
mod system;
mod tar;
mod tree;

pub use faults::LostSwap;
pub use helper::{OldHelper, PhoneData};
pub use packages::{FakeApp, apk_dir};
#[cfg(unix)]
pub use program::make_program;
pub use system::FakeWifi;
pub use tar::PARTIAL_MTIME;
pub use tree::Node;

#[derive(Debug)]
struct State {
    fs: tree::Tree,
    log: Vec<String>,
    /// The streams that phonehop gave up on, as in `log`.
    abandoned: Vec<String>,
    /// Bytes of file data that `tar -c` streams of this phone held.
    data_read: u64,
    free_kb: u64,
    faults: faults::Faults,
    sys: system::SysState,
    pkg: packages::PkgState,
    data: PhoneData,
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
                fs: tree::Tree::new(sdk),
                log: Vec::new(),
                abandoned: Vec::new(),
                data_read: 0,
                free_kb: 50_000_000,
                faults: Default::default(),
                sys: Default::default(),
                pkg: Default::default(),
                data: Default::default(),
            })),
        };
        d.put_dir(STORAGE_ROOT, 0);
        d.put_dir(&format!("{STORAGE_ROOT}/Android"), 0); // on nearly every phone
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

    /// Bytes of file data that the `tar -c` streams of this phone held (headers not
    /// counted), whether phonehop read them to their end or not.
    pub fn bytes_read(&self) -> u64 {
        self.state.lock().unwrap().data_read
    }

    /// The commands whose stream phonehop gave up on (`SourceStream::abandon`), as in `log`.
    pub fn abandoned(&self) -> Vec<String> {
        self.state.lock().unwrap().abandoned.clone()
    }

    fn out(code: i32, stdout: impl Into<Vec<u8>>, stderr: &str) -> CmdOutput {
        CmdOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn adb_is_root(&self) -> bool {
        self.info.root == RootMode::Adbd && !self.state.lock().unwrap().faults.adb_root_lost
    }

    /// Why the phone does not do this: the command asks for root and does not get it, or it
    /// needs root and does not ask. The second only shows with `su`: after `adb root`, every
    /// command runs as root.
    fn root_refused(&self, cmd: &Cmd) -> Option<&'static str> {
        if !cmd.is_root() {
            let private = cmd.argv().iter().any(|a| is_private(a));
            return (private && !self.adb_is_root()).then_some("Permission denied");
        }
        if self.root_has_ended() {
            return Some("Permission denied");
        }
        match self.info.root {
            RootMode::None => Some("su: not found"),
            RootMode::Su => None,
            RootMode::Adbd if self.adb_is_root() => None,
            // The shell user runs it instead, and may do this much.
            RootMode::Adbd if cmd.argv().starts_with(&["am".into(), "force-stop".into()]) => None,
            RootMode::Adbd if cmd.argv() == ["id"] => None,
            RootMode::Adbd => Some("Permission denied"),
        }
    }

    /// The answer about a path that only the first unlock makes readable. `ls`, `du`, `df`,
    /// `mkdir`, `tar` and a `find` for the names in a folder look for themselves.
    fn still_locked(&self, a: &[&str]) -> Option<CmdOutput> {
        let looks = ["ls", "du", "df", "mkdir", "tar"].contains(&a[0]) || a.ends_with(&LIST_NAMES);
        if looks || !self.state.lock().unwrap().fs.locked {
            return None;
        }
        let path = a.iter().find(|p| tree::needs_unlock(p))?;
        let code = i32::from(a[0] != "rm"); // `rm -f` does not mind
        let why = format!("{}: {path}: {}\n", a[0], tree::NOT_FOUND);
        Some(Self::out(code, "", &why))
    }

    fn getprop(&self) -> String {
        let i = &self.info;
        format!(
            "[ro.product.model]: [{}]\n[ro.product.manufacturer]: [{}]\n[ro.build.version.release]: [{}]\n[ro.build.version.sdk]: [{}]\n[ro.product.cpu.abi]: [{}]\n",
            i.model, i.manufacturer, i.android_release, i.sdk, i.abi
        )
    }
}

/// A path the shell user may not read. APK files and its own folder it may.
fn is_private(path: &str) -> bool {
    let open = ["/data/app/", "/data/local/tmp"];
    path.starts_with("/data/") && !open.iter().any(|o| path.starts_with(o))
}

/// The shell says how a command ended, also when it failed.
fn with_end_mark(cmd: &Cmd, mut out: CmdOutput) -> CmdOutput {
    if cmd.wants_end_mark() {
        let mark = format!("{END_MARK} {}\n", out.code);
        out.stdout.extend_from_slice(mark.as_bytes());
        out.code = 0; // echo's
    }
    out
}

impl Device for FakeDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn run(&self, cmd: &Cmd) -> Result<CmdOutput> {
        self.enter(cmd)?;
        let line = cmd.render_for(self.info.root);
        if let Some(out) = self.answer_of_fault(&line) {
            return Ok(with_end_mark(cmd, out));
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        if let Some(why) = self.root_refused(cmd) {
            return Ok(Self::out(1, "", why));
        }
        if let Some(out) = self.still_locked(&a) {
            return Ok(with_end_mark(cmd, out));
        }
        if self.scan_hangs(&a) {
            // What the limit of a short command leaves (`AdbDevice::run`).
            self.scan_given_up(None);
            return Ok(Self::out(-1, "", "timed out"));
        }
        if a.starts_with(&["pm", "install-commit"]) {
            self.commit_wait()?;
        }
        let of_people = helper::query(self, &a).or_else(|| helper::default_account(self, &a));
        let mut out = match a.as_slice() {
            _ if of_people.is_some() => of_people.expect("just seen"),
            ["getprop"] => Self::out(0, self.getprop(), ""),
            ["id"] if self.adb_is_root() || (cmd.is_root() && self.info.root == RootMode::Su) => {
                Self::out(0, "uid=0(root) gid=0(root)\n", "")
            }
            ["id"] => Self::out(0, "uid=2000(shell) gid=2000(shell)\n", ""),
            ["content", "query", ..] => {
                let left = &mut self.state.lock().unwrap().faults.no_media_for;
                let is_there = *left == 0;
                *left = left.saturating_sub(1);
                if is_there {
                    Self::out(0, "No result found.\n", "")
                } else {
                    Self::out(
                        0,
                        "",
                        "Error while accessing provider:media\njava.lang.IllegalArgumentException: Volume external_primary not found\n",
                    )
                }
            }
            // Tried 2026-12-21: API 28 throws for scan_volume but still exits 0; 29/30 untested.
            // `content` reports the error with System.err + printStackTrace, so it lands on stderr.
            ["content", "call", ..] if self.info.sdk < 31 => Self::out(
                0,
                "",
                "Error while accessing provider:media\njava.lang.UnsupportedOperationException: Unsupported call: scan_volume\n",
            ),
            ["content", "call", ..] | ["am", "broadcast", ..] | ["sh", "-c", _] => {
                self.empty_files(|faults| &mut faults.emptied_by_refresh);
                Self::out(0, "", "")
            }
            _ => match files::run(self, &a)
                .or_else(|| system::run(self, cmd, &a))
                .or_else(|| packages::run(self, cmd, &a))
                .or_else(|| helper::app_ops(self, &a))
                .or_else(|| helper::old_helper(self, &a))
            {
                Some(o) => o,
                None => Self::out(127, "", "fake: unknown command"),
            },
        };
        if cmd.wants_confirmation() && out.code == 0 {
            out.stdout
                .extend_from_slice(format!("{CONFIRMATION}\n").as_bytes());
        }
        self.cut_answer(&line, with_end_mark(cmd, out))
    }

    fn run_within(&self, cmd: &Cmd, limit: Duration) -> Result<Option<CmdOutput>> {
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        if self.scan_hangs(&a) {
            self.enter(cmd)?;
            self.scan_given_up(Some(limit));
            return Ok(None);
        }
        self.run(cmd).map(Some)
    }

    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>> {
        self.enter_stream(cmd)?;
        if self.root_refused(cmd).is_some() {
            return Ok(tar::no_source(self));
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        Ok(Box::new(Watched {
            inner: helper::read_stream(self, &a).unwrap_or_else(|| tar::read_stream(self, &a)),
            dev: self.clone(),
            line: cmd.render_for(self.info.root),
        }))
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
        if let Some(why) = self.root_refused(cmd) {
            return Ok(tar::no_sink(self, why));
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        let confirmed = cmd.wants_confirmation();
        if let Some(sink) = system::write_stream(self, &a, confirmed)
            .or_else(|| packages::write_stream(self, &a, confirmed))
            .or_else(|| helper::write_stream(self, &a))
        {
            return Ok(sink);
        }
        Ok(tar::write_stream(self, &a, cmd.wants_confirmation()))
    }

    fn root_answers(&self, how: RootMode) -> Result<bool> {
        if how != RootMode::None && how == self.info.root {
            let id = self.run(&Cmd::new("id").root())?;
            return Ok(id.text().starts_with("uid=0"));
        }
        let st = self.state.lock().unwrap();
        Ok(how == RootMode::Su && st.faults.su_once_unlocked && !st.fs.locked)
    }

    fn wait_until_back(&self, _timeout: Duration) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.faults.stays_gone {
            return Err(Error::DeviceGone(self.info.serial.clone()));
        }
        st.faults.gone_for = 0;
        if std::mem::take(&mut st.faults.restarts) {
            st.fs.locked = true;
            st.faults.no_storage_for = 0;
            st.sys.framework_running = true;
            st.sys.starting_for = std::mem::take(&mut st.faults.starting_for);
            st.faults.adb_root_lost = self.info.root == RootMode::Adbd;
        }
        Ok(())
    }
}

/// A stream of the fake phone that notes when phonehop gives up on it.
struct Watched {
    inner: Box<dyn SourceStream>,
    dev: FakeDevice,
    line: String,
}

impl std::io::Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl SourceStream for Watched {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        self.inner.finish()
    }
    fn abandon(self: Box<Self>) -> Result<CmdOutput> {
        self.dev.state.lock().unwrap().abandoned.push(self.line);
        self.inner.abandon()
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
    fn a_private_path_needs_a_root_command() {
        let read = |mode, cmd: Cmd| {
            let d = FakeDevice::android(34).with_root(mode);
            d.put_file("/data/data/com.a.b/x", b"x", 1);
            d.put_file("/data/app/com.a.b/base.apk", b"a", 1);
            d.run(&cmd).unwrap().code == 0
        };
        let private = || Cmd::new("cat").arg("/data/data/com.a.b/x");
        let apk = || Cmd::new("cat").arg("/data/app/com.a.b/base.apk");
        for (mode, plain, root) in [
            (RootMode::None, false, false),
            (RootMode::Su, false, true),
            (RootMode::Adbd, true, true),
        ] {
            assert_eq!(read(mode, private()), plain, "{mode:?}");
            assert_eq!(read(mode, private().root()), root, "{mode:?}");
            assert!(read(mode, apk()), "{mode:?}");
        }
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
