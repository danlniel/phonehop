use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::parse::{ListedDevice, info_from_props, is_root_id, parse_devices_l, parse_getprop};
use super::{CmdOutput, Device, SinkStream, SourceStream};
use crate::device::cmd::Cmd;
use crate::model::phone::{DeviceInfo, RootMode};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct Adb {
    path: PathBuf,
}

pub fn shell_args(serial: &str, remote: &str) -> Vec<String> {
    vec![
        "-s".into(),
        serial.into(),
        "shell".into(),
        "-T".into(),
        remote.into(),
    ]
}

pub fn classify_failure(serial: &str, stderr: &str) -> Option<Error> {
    let s = stderr.to_ascii_lowercase();
    let gone = (s.contains("device '") && s.contains("not found"))
        || s.contains("no devices/emulators found")
        || s.contains("device offline")
        || s.trim() == "error: closed";
    gone.then(|| Error::DeviceGone(serial.to_string()))
}

/// adb ends like this when the phone goes away while a command runs: exit 255, no message.
/// A program on the phone that exits 255 says why on stdout or stderr.
fn silent_loss(code: i32, stdout: &[u8], stderr: &str) -> bool {
    code == 255 && stdout.is_empty() && stderr.trim().is_empty()
}

impl Adb {
    pub fn new(path: PathBuf) -> Self {
        Adb { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every adb process starts here. The first one may start the adb server, which
    /// outlives phonehop: keep the backup password out of its environment.
    fn command(&self) -> Command {
        let mut c = Command::new(&self.path);
        c.env_remove("PHONEHOP_PASSWORD");
        c
    }

    pub fn devices(&self) -> Result<Vec<ListedDevice>> {
        let out = self
            .command()
            .args(["devices", "-l"])
            .output()
            .map_err(|e| Error::AdbFailed(format!("cannot run {}: {e}", self.path.display())))?;
        if !out.status.success() {
            return Err(Error::AdbFailed(
                String::from_utf8_lossy(&out.stderr).into(),
            ));
        }
        Ok(parse_devices_l(
            &String::from_utf8_lossy(&out.stdout).replace('\r', ""),
        ))
    }

    pub fn open(&self, serial: &str) -> Result<AdbDevice> {
        let mut dev = AdbDevice {
            adb: self.clone(),
            info: DeviceInfo {
                serial: serial.into(),
                model: String::new(),
                manufacturer: String::new(),
                android_release: String::new(),
                sdk: 0,
                abi: String::new(),
                root: RootMode::None,
            },
        };
        let cmd = Cmd::new("getprop");
        let props = parse_getprop(&dev.run(&cmd)?.check(&cmd)?.text());
        let root = dev.detect_root();
        dev.info = info_from_props(serial, &props, root)?;
        Ok(dev)
    }
}

#[derive(Debug)]
pub struct AdbDevice {
    adb: Adb,
    info: DeviceInfo,
}

fn drain<R: Read + Send + 'static>(mut r: R) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        buf
    })
}

impl AdbDevice {
    fn command(&self, cmd: &Cmd) -> Command {
        let mut c = self.adb.command();
        c.args(shell_args(
            &self.info.serial,
            &cmd.render_for(self.info.root),
        ));
        c
    }

    fn spawn(&self, cmd: &Cmd, stdin: Stdio) -> Result<Child> {
        self.command(cmd)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::AdbFailed(e.to_string()))
    }

    fn finish_child(
        &self,
        mut child: Child,
        stdout: Vec<u8>,
        stderr: JoinHandle<Vec<u8>>,
    ) -> Result<CmdOutput> {
        let status = child.wait()?;
        let stderr = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).to_string();
        let code = status.code().unwrap_or(-1);
        if code != 0 {
            if let Some(e) = classify_failure(&self.info.serial, &stderr) {
                return Err(e);
            }
            // A short command may also really answer 255 with nothing: ask adb.
            if silent_loss(code, &stdout, &stderr) && !self.connected() {
                return Err(Error::DeviceGone(self.info.serial.clone()));
            }
        }
        Ok(CmdOutput {
            code,
            stdout,
            stderr,
        })
    }

    fn connected(&self) -> bool {
        self.adb.devices().is_ok_and(|list| {
            list.iter()
                .any(|d| d.serial == self.info.serial && d.state == "device")
        })
    }

    fn run_with_timeout(&self, cmd: &Cmd, timeout: Duration) -> Result<CmdOutput> {
        let mut child = self.spawn(cmd, Stdio::null())?;
        let out = drain(child.stdout.take().unwrap());
        let err = drain(child.stderr.take().unwrap());
        let deadline = Instant::now() + timeout;
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(CmdOutput {
                    code: -1,
                    stdout: Vec::new(),
                    stderr: "timed out".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let stdout = out.join().unwrap_or_default();
        self.finish_child(child, stdout, err)
    }

    fn detect_root(&self) -> RootMode {
        if let Ok(o) = self.run(&Cmd::new("id")) {
            if is_root_id(&o.text()) {
                return RootMode::Adbd;
            }
        }
        match self.run_with_timeout(&Cmd::new("su").args(["-c", "id"]), Duration::from_secs(15)) {
            Ok(o) if is_root_id(&o.text()) => RootMode::Su,
            _ => RootMode::None,
        }
    }
}

impl Device for AdbDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn run(&self, cmd: &Cmd) -> Result<CmdOutput> {
        self.run_with_timeout(cmd, Duration::from_secs(600))
    }

    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>> {
        let mut child = self.spawn(cmd, Stdio::null())?;
        let stdout = child.stdout.take().unwrap();
        let stderr = drain(child.stderr.take().unwrap());
        Ok(Box::new(AdbSource {
            serial: self.info.serial.clone(),
            child,
            stdout,
            stderr,
        }))
    }

    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>> {
        let mut child = self.spawn(cmd, Stdio::piped())?;
        let stdin = child.stdin.take().unwrap();
        let stdout = drain(child.stdout.take().unwrap());
        let stderr = drain(child.stderr.take().unwrap());
        Ok(Box::new(AdbSink {
            serial: self.info.serial.clone(),
            child,
            stdin: Some(stdin),
            stdout,
            stderr,
        }))
    }

    fn wait_until_back(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.connected() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err(Error::DeviceGone(self.info.serial.clone()))
    }
}

struct AdbSource {
    serial: String,
    child: Child,
    stdout: ChildStdout,
    stderr: JoinHandle<Vec<u8>>,
}

impl Read for AdbSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stdout.read(buf)
    }
}

impl SourceStream for AdbSource {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        let AdbSource {
            serial,
            mut child,
            stdout,
            stderr,
        } = *self;
        drop(stdout);
        let status = child.wait()?;
        let stderr = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).to_string();
        let code = status.code().unwrap_or(-1);
        if code != 0 {
            if let Some(e) = classify_failure(&serial, &stderr) {
                return Err(e);
            }
            if silent_loss(code, &[], &stderr) {
                return Err(Error::DeviceGone(serial));
            }
        }
        Ok(CmdOutput {
            code,
            stdout: Vec::new(),
            stderr,
        })
    }
}

struct AdbSink {
    serial: String,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: JoinHandle<Vec<u8>>,
    stderr: JoinHandle<Vec<u8>>,
}

impl Write for AdbSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stdin
            .as_mut()
            .expect("stdin open until finish")
            .write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.stdin
            .as_mut()
            .expect("stdin open until finish")
            .flush()
    }
}

impl SinkStream for AdbSink {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        let AdbSink {
            serial,
            mut child,
            stdin,
            stdout,
            stderr,
        } = *self;
        drop(stdin);
        let status = child.wait()?;
        let stdout = stdout.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).to_string();
        let code = status.code().unwrap_or(-1);
        if code != 0 {
            if let Some(e) = classify_failure(&serial, &stderr) {
                return Err(e);
            }
            if silent_loss(code, &stdout, &stderr) {
                return Err(Error::DeviceGone(serial));
            }
        }
        Ok(CmdOutput {
            code,
            stdout,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_shell_args_with_serial_and_no_pty() {
        assert_eq!(
            shell_args(
                "emulator-5554",
                "tar -c -f - -C /storage/emulated/0 'My Photos'"
            ),
            vec![
                "-s",
                "emulator-5554",
                "shell",
                "-T",
                "tar -c -f - -C /storage/emulated/0 'My Photos'"
            ]
        );
    }

    #[test]
    fn adb_processes_do_not_inherit_the_backup_password() {
        let adb = Adb::new("adb".into());
        let dev = AdbDevice {
            adb: adb.clone(),
            info: DeviceInfo {
                serial: "S1".into(),
                model: String::new(),
                manufacturer: String::new(),
                android_release: String::new(),
                sdk: 34,
                abi: String::new(),
                root: RootMode::None,
            },
        };
        for c in [adb.command(), dev.command(&Cmd::new("id"))] {
            assert!(
                c.get_envs()
                    .any(|(k, v)| k == "PHONEHOP_PASSWORD" && v.is_none()),
                "{c:?}"
            );
        }
    }

    #[test]
    fn classifies_disconnects() {
        for msg in [
            "error: device 'ABC' not found",
            "adb: no devices/emulators found",
            "error: device offline",
            "error: closed",
        ] {
            assert!(
                matches!(classify_failure("ABC", msg), Some(Error::DeviceGone(s)) if s == "ABC"),
                "{msg}"
            );
        }
        assert!(classify_failure("ABC", "tar: DCIM: No such file or directory").is_none());
    }

    /// A stand-in for adb: `devices` prints `listed`, everything else runs `body`.
    #[cfg(unix)]
    fn scripted(dir: &Path, listed: &str, body: &str) -> AdbDevice {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("adb");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = devices ]; then printf 'List of devices attached\\n{listed}'; exit 0; fi\n{body}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        AdbDevice {
            adb: Adb::new(path),
            info: DeviceInfo {
                serial: "S1".into(),
                model: String::new(),
                manufacturer: String::new(),
                android_release: String::new(),
                sdk: 34,
                abi: String::new(),
                root: RootMode::None,
            },
        }
    }

    /// adb 36 and 37 end like this when the phone goes away while a command runs: exit 255
    /// and not one word (checked with a server that drops the connection).
    #[cfg(unix)]
    #[test]
    fn a_silent_255_is_a_lost_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = scripted(tmp.path(), "", "cat >/dev/null; exit 255");
        let cmd = Cmd::new("tar");
        let gone = |r: Result<CmdOutput>| matches!(r, Err(Error::DeviceGone(s)) if s == "S1");
        assert!(gone(dev.write_stream(&cmd).unwrap().finish()));
        assert!(gone(dev.read_stream(&cmd).unwrap().finish()));
        assert!(gone(dev.run(&cmd)));
    }

    /// A program on the phone can exit 255, too: it says why, or the phone is still there.
    #[cfg(unix)]
    #[test]
    fn a_255_from_the_phone_stays_an_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let cmd = Cmd::new("pm");
        let dev = scripted(
            tmp.path(),
            "S1 device\\n",
            "cat >/dev/null; echo Failure; exit 255",
        );
        let out = dev.write_stream(&cmd).unwrap().finish().unwrap();
        assert_eq!((out.code, out.text().trim()), (255, "Failure"));
        let dev = scripted(tmp.path(), "S1 device\\n", "exit 255");
        assert_eq!(dev.run(&cmd).unwrap().code, 255);
    }

    /// Runs only with a phone or emulator: PHONEHOP_TEST_SERIAL=emulator-5554 cargo test -p phonehop-core real_device
    #[test]
    fn real_device_probe_and_stream() {
        let Ok(serial) = std::env::var("PHONEHOP_TEST_SERIAL") else {
            return;
        };
        let adb = Adb::new(
            std::env::var("PHONEHOP_ADB")
                .unwrap_or_else(|_| "adb".into())
                .into(),
        );
        let dev = adb.open(&serial).unwrap();
        assert!(dev.info().sdk >= 28);
        let mut s = dev
            .read_stream(&Cmd::new("tar").args([
                "-c",
                "-f",
                "-",
                "-C",
                "/storage/emulated/0",
                "Download",
            ]))
            .unwrap();
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut s, &mut buf).unwrap();
        assert_eq!(s.finish().unwrap().code, 0);
        assert!(
            buf.len() >= 1024,
            "a tar stream is at least two 512-byte blocks"
        );
    }
}
