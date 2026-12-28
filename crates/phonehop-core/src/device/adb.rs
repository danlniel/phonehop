use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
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
    /// See `hides_a_lost_phone`; asked once.
    hides_a_lost_phone: Arc<OnceLock<bool>>,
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

/// Is this line adb's own word that it has no phone (any more)? adb starts its messages with
/// `error: ` in small letters or with the name of its file: `adb: `, on Windows `adb.exe: `.
/// What a program on the phone writes comes the same way, but looks different.
fn says_phone_is_gone(adb: &Path, line: &str) -> bool {
    let Some((who, says)) = line.trim().split_once(": ") else {
        return false;
    };
    let is_adb =
        who.to_ascii_lowercase().contains("adb") || adb.file_name().is_some_and(|name| name == who);
    if who != "error" && !is_adb {
        return false;
    }
    (says.contains("device '") && says.contains("not found"))
        || says == "closed"
        || [
            "no devices/emulators found",
            "device offline",
            "device unauthorized",
            "device still ", // "authorizing", "connecting"
            "protocol fault",
            "cannot connect to daemon",
        ]
        .iter()
        .any(|text| says.contains(text))
}

/// `adb` is the program that wrote it.
pub fn classify_failure(adb: &Path, serial: &str, stderr: &str) -> Option<Error> {
    let gone = stderr.lines().any(|line| says_phone_is_gone(adb, line));
    gone.then(|| Error::DeviceGone(serial.to_string()))
}

/// adb ends with this code when the phone goes away while a command runs. It says nothing
/// about it, but some of the command's own output may have arrived before.
const LOST_CODE: i32 = 255;

/// The first version that ends with `LOST_CODE`. An older one ends with 0.
const TELLS_A_LOST_PHONE: [u32; 3] = [35, 0, 1];

/// Reads `Version 35.0.1-11580240` in the output of `adb version`; zeros without such a line.
fn parse_adb_version(text: &str) -> [u32; 3] {
    let number = text.lines().find_map(|l| l.trim().strip_prefix("Version "));
    let mut parts = number
        .unwrap_or_default()
        .split(|c: char| !c.is_ascii_digit())
        .map(|part| part.parse().unwrap_or(0));
    std::array::from_fn(|_| parts.next().unwrap_or(0))
}

/// How long the phone's user has to allow root on the screen.
const ROOT_QUESTION_LIMIT: Duration = Duration::from_secs(15);

impl Adb {
    pub fn new(path: PathBuf) -> Self {
        Adb {
            path,
            hides_a_lost_phone: Arc::default(),
        }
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

    /// Does this adb end with 0 when the phone goes away while a command runs? One that does
    /// not say its version counts as old.
    fn hides_a_lost_phone(&self) -> bool {
        *self.hides_a_lost_phone.get_or_init(|| {
            let version = self.command().arg("version").output();
            let text = version.map(|o| o.stdout).unwrap_or_default();
            parse_adb_version(&String::from_utf8_lossy(&text)) < TELLS_A_LOST_PHONE
        })
    }

    /// Is the phone there, and ready for commands?
    fn lists(&self, serial: &str) -> bool {
        self.devices().is_ok_and(|list| {
            list.iter()
                .any(|d| d.serial == serial && d.state == "device")
        })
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Short,
    Stream,
}

/// An adb process that runs a command on the phone.
struct Running {
    adb: Adb,
    serial: String,
    /// Shared with `READING` while it reads a stream from the phone.
    child: Arc<Mutex<Child>>,
    stderr: JoinHandle<Vec<u8>>,
}

impl Running {
    fn child(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for its end, and tells an answer of the phone from a lost phone.
    fn finish(self, kind: Kind, stdout: Vec<u8>) -> Result<CmdOutput> {
        let status = self.child().wait()?;
        let stderr = self.stderr.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr).to_string();
        let code = status.code().unwrap_or(-1);
        if code != 0 {
            if let Some(e) = classify_failure(self.adb.path(), &self.serial, &stderr) {
                return Err(e);
            }
        }
        // A phone that is back by now is not noticed here: what must be complete says so itself.
        if code == 0 && self.adb.hides_a_lost_phone() && !self.adb.lists(&self.serial) {
            return Err(Error::DeviceGone(self.serial));
        }
        if code == LOST_CODE {
            // What reads or writes a stream says why it fails. Without a word it was adb, also
            // when the phone is back by now. A short command may really answer this.
            let silent = stdout.is_empty() && stderr.trim().is_empty();
            if (kind == Kind::Stream && silent) || !self.adb.lists(&self.serial) {
                return Err(Error::DeviceGone(self.serial));
            }
        }
        Ok(CmdOutput {
            code,
            stdout,
            stderr,
        })
    }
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

    fn spawn(&self, cmd: &Cmd, stdin: Stdio) -> Result<Running> {
        let mut child = self
            .command(cmd)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::AdbFailed(e.to_string()))?;
        Ok(Running {
            adb: self.adb.clone(),
            serial: self.info.serial.clone(),
            stderr: drain(child.stderr.take().unwrap()),
            child: Arc::new(Mutex::new(child)),
        })
    }

    fn run_with_timeout(&self, cmd: &Cmd, timeout: Duration) -> Result<CmdOutput> {
        Ok(self.run_until(cmd, timeout)?.unwrap_or_else(|| CmdOutput {
            code: -1,
            stdout: Vec::new(),
            stderr: "timed out".into(),
        }))
    }

    /// The command's answer, or `None` when it took longer than `timeout` and was ended.
    fn run_until(&self, cmd: &Cmd, timeout: Duration) -> Result<Option<CmdOutput>> {
        let run = self.spawn(cmd, Stdio::null())?;
        let out = drain(run.child().stdout.take().unwrap());
        let deadline = Instant::now() + timeout;
        while run.child().try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let _ = run.child().kill();
                let _ = run.child().wait();
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        run.finish(Kind::Short, out.join().unwrap_or_default())
            .map(Some)
    }

    fn root_answers_within(&self, how: RootMode, limit: Duration) -> Result<bool> {
        let id = match how {
            RootMode::None => return Ok(false),
            RootMode::Adbd => Cmd::new("id"),
            RootMode::Su => Cmd::new("su").args(["-c", "id"]),
        };
        Ok(is_root_id(&self.run_with_timeout(&id, limit)?.text()))
    }

    fn detect_root(&self) -> RootMode {
        [RootMode::Adbd, RootMode::Su]
            .into_iter()
            .find(|how| self.root_answers(*how).unwrap_or(false))
            .unwrap_or(RootMode::None)
    }
}

impl Device for AdbDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn run(&self, cmd: &Cmd) -> Result<CmdOutput> {
        self.run_with_timeout(cmd, Duration::from_secs(600))
    }

    fn run_within(&self, cmd: &Cmd, limit: Duration) -> Result<Option<CmdOutput>> {
        match self.run_until(cmd, limit)? {
            // adb may wait without a word for a phone that has gone.
            None if !self.adb.lists(&self.info.serial) => {
                Err(Error::DeviceGone(self.info.serial.clone()))
            }
            out => Ok(out),
        }
    }

    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>> {
        let run = self.spawn(cmd, Stdio::null())?;
        let stdout = run.child().stdout.take();
        let mut reading = READING.lock().unwrap_or_else(|e| e.into_inner());
        reading.retain(|(_, child)| child.strong_count() > 0);
        reading.push((run.serial.clone(), Arc::downgrade(&run.child)));
        drop(reading);
        Ok(Box::new(AdbSource {
            run: Some(run),
            stdout,
        }))
    }

    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>> {
        let run = self.spawn(cmd, Stdio::piped())?;
        let stdin = run.child().stdin.take().unwrap();
        let stdout = drain(run.child().stdout.take().unwrap());
        Ok(Box::new(AdbSink { run, stdin, stdout }))
    }

    fn root_answers(&self, how: RootMode) -> Result<bool> {
        self.root_answers_within(how, ROOT_QUESTION_LIMIT)
    }

    fn wait_until_back(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.adb.lists(&self.info.serial) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err(Error::DeviceGone(self.info.serial.clone()))
    }
}

/// The adb processes that read a stream from a phone now, by the phone's serial.
static READING: Mutex<Vec<(String, Weak<Mutex<Child>>)>> = Mutex::new(Vec::new());

/// Ends the adb of every stream that reads a phone now, for a way out that runs no `Drop`
/// (`process::exit`): adb would read the phone's `tar -c` on to its end (spec §14 S20). What
/// the phone has written is in the cleanup journal, as after any stop.
pub fn end_streams() {
    end_streams_of(|_| true);
}

fn end_streams_of(which: impl Fn(&str) -> bool) {
    let mut reading = READING.lock().unwrap_or_else(|e| e.into_inner());
    reading.retain(|(serial, child)| {
        if !which(serial) {
            return child.strong_count() > 0;
        }
        let Some(child) = child.upgrade() else {
            return false;
        };
        // Busy: it is being waited for, so it ends anyway.
        let mut child = match child.try_lock() {
            Ok(c) => c,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        // A child that was waited for already is not signalled: its id may be another's.
        let _ = child.kill();
        let _ = child.wait();
        false
    });
}

/// How long adb may take to end by itself once its stream is given up on: long enough to
/// notice a phone that went away at the same moment (spec §14 S20).
const ABANDON_GRACE: Duration = Duration::from_secs(1);

struct AdbSource {
    /// None once the stream has ended.
    run: Option<Running>,
    stdout: Option<ChildStdout>,
}

impl AdbSource {
    /// The adb process, which `Drop` then leaves alone. adb must not wait for someone to
    /// read the rest.
    fn close(&mut self) -> Running {
        drop(self.stdout.take());
        self.run.take().expect("a stream ends only once")
    }
}

impl Read for AdbSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match &mut self.stdout {
            Some(stdout) => stdout.read(buf),
            None => Ok(0),
        }
    }
}

impl SourceStream for AdbSource {
    fn finish(mut self: Box<Self>) -> Result<CmdOutput> {
        self.close().finish(Kind::Stream, Vec::new())
    }

    fn abandon(mut self: Box<Self>) -> Result<CmdOutput> {
        let run = self.close();
        let deadline = Instant::now() + ABANDON_GRACE;
        while run.child().try_wait()?.is_none() {
            if Instant::now() >= deadline {
                // Killed, it says nothing: what the stream was read into failed anyway.
                let _ = run.child().kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        run.finish(Kind::Stream, Vec::new())
    }
}

/// Dropped without an end (an error, a panic): adb would read the phone's stream on.
impl Drop for AdbSource {
    fn drop(&mut self) {
        if let Some(run) = &self.run {
            let mut child = run.child();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct AdbSink {
    run: Running,
    stdin: ChildStdin,
    stdout: JoinHandle<Vec<u8>>,
}

impl Write for AdbSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stdin.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.stdin.flush()
    }
}

impl SinkStream for AdbSink {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        // The end of the input: the command on the phone waits for it.
        drop(self.stdin);
        let stdout = self.stdout.join().unwrap_or_default();
        self.run.finish(Kind::Stream, stdout)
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

    /// The texts are from adb's source (`transport.cpp`, `adb_client.cpp`).
    #[test]
    fn everything_adb_says_about_a_lost_phone_is_understood() {
        for msg in [
            "error: device 'ABC' not found",
            "adb: device 'ABC' not found",
            "adb: no devices/emulators found",
            "error: device offline",
            "error: device still connecting",
            "error: device still authorizing",
            "error: device unauthorized.\nThis adb server's $ADB_VENDOR_KEYS is not set\nTry 'adb kill-server' if that seems wrong.",
            "error: closed",
            "error: protocol fault (couldn't read status): Connection reset by peer",
            "error: protocol fault (no status)",
            "adb: failed to get feature set: device offline",
            "error: cannot connect to daemon at tcp:5037: Connection refused",
            "tar: DCIM/a.jpg: Permission denied\nerror: closed\r\n",
            // adb starts with the name of its own file: on Windows, wrapped, or renamed.
            "adb.exe: device 'ABC' not found\r\n",
            "adb.exe: device offline\r\n",
            "adb.exe: no devices/emulators found\r\n",
            "ADB.EXE: device unauthorized.\r\n",
            ".adb-wrapped: device offline",
            "bridge-34: device offline",
        ] {
            let found = classify_failure(Path::new("/opt/bridge-34"), "ABC", msg);
            assert!(
                matches!(found, Some(Error::DeviceGone(s)) if s == "ABC"),
                "{msg}"
            );
        }
        // Programs on the phone talk about closed files and lost connections, too.
        for msg in [
            "tar: DCIM: No such file or directory",
            "Error: java.io.IOException: closed",
            "tar: device offline.jpg: Permission denied",
            "cat: protocol fault: No such file or directory",
            "ls: /data/data/com.x: Permission denied",
            "tar: adb.exe: device offline: Permission denied",
            "",
        ] {
            let found = classify_failure(Path::new("/usr/bin/adb"), "ABC", msg);
            assert!(found.is_none(), "{msg}");
        }
    }

    /// A stand-in for adb: `devices` prints `listed`, everything else runs `body`.
    #[cfg(unix)]
    fn scripted(dir: &Path, listed: &str, body: &str) -> AdbDevice {
        let path = dir.join("adb");
        crate::fake_phone::make_program(
            &path,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = devices ]; then printf 'List of devices attached\\n{listed}'; exit 0; fi\n{body}\n"
            ),
        );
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

    /// Part of the answer had arrived, or `tar` had complained, when the phone went away: adb
    /// ends with 255 all the same, and no longer lists the phone.
    #[cfg(unix)]
    #[test]
    fn a_phone_lost_in_the_middle_of_an_answer_is_a_lost_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let body =
            "cat >/dev/null; echo package:com.a; echo 'tar: x: Permission denied' >&2; exit 255";
        let cmd = Cmd::new("pm");
        let gone = |r: Result<CmdOutput>| matches!(r, Err(Error::DeviceGone(s)) if s == "S1");
        let away = scripted(tmp.path(), "", body);
        assert!(gone(away.run(&cmd)));
        assert!(gone(away.write_stream(&cmd).unwrap().finish()));
        let mut source = away.read_stream(&cmd).unwrap();
        std::io::copy(&mut source, &mut std::io::sink()).unwrap();
        assert!(gone(source.finish()));
        // Still there: then it is what the program answered.
        let here = scripted(tmp.path(), "S1 device\\n", body);
        assert_eq!(here.run(&cmd).unwrap().code, 255);
        let mut source = here.read_stream(&cmd).unwrap();
        std::io::copy(&mut source, &mut std::io::sink()).unwrap();
        assert_eq!(source.finish().unwrap().code, 255);
    }

    /// A stand-in for adb that writes without end and does not stop when nobody reads on:
    /// real adb reads a phone's `tar -c` to its end that way. It writes its process id
    /// into `pid` first.
    #[cfg(unix)]
    fn endless(dir: &Path, pid: &Path) -> AdbDevice {
        let body = format!(
            "echo $$ > '{}'; trap '' PIPE; while :; do echo data; done 2>/dev/null",
            pid.display()
        );
        scripted(dir, "S1 device\\n", &body)
    }

    /// Is the process whose id is in this file still there?
    #[cfg(unix)]
    fn runs(pid: &Path) -> bool {
        let pid = std::fs::read_to_string(pid).unwrap();
        let alive = Command::new("kill").args(["-0", pid.trim()]).status();
        alive.unwrap().success()
    }

    /// A stream that phonehop gives up on (its other side failed) does not wait until adb has
    /// read the phone's whole `tar -c`: adb is stopped within about a second.
    #[cfg(unix)]
    #[test]
    fn an_abandoned_stream_stops_its_adb() {
        let tmp = tempfile::tempdir().unwrap();
        let pid = tmp.path().join("pid");
        let dev = endless(tmp.path(), &pid);
        let mut source = dev.read_stream(&Cmd::new("tar")).unwrap();
        source.read_exact(&mut [0; 4]).unwrap();
        let start = Instant::now();
        let ended = source.abandon();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
        assert!(!matches!(ended, Err(Error::DeviceGone(_))), "{ended:?}");
        assert!(!runs(&pid));
    }

    /// A phone lost just when its stream is given up on is still named: adb ends by itself
    /// within that second.
    #[cfg(unix)]
    #[test]
    fn a_phone_lost_while_its_stream_is_abandoned_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = scripted(tmp.path(), "", "echo data; sleep 0.3; exit 255");
        let mut source = dev.read_stream(&Cmd::new("tar")).unwrap();
        source.read_exact(&mut [0; 4]).unwrap();
        let ended = source.abandon();
        assert!(
            matches!(&ended, Err(Error::DeviceGone(s)) if s == "S1"),
            "{ended:?}"
        );
    }

    /// A stream dropped without an end (a panic, say) does not leave adb running.
    #[cfg(unix)]
    #[test]
    fn a_dropped_stream_stops_its_adb() {
        let tmp = tempfile::tempdir().unwrap();
        let pid = tmp.path().join("pid");
        let dev = endless(tmp.path(), &pid);
        let mut source = dev.read_stream(&Cmd::new("tar")).unwrap();
        source.read_exact(&mut [0; 4]).unwrap();
        drop(source);
        assert!(!runs(&pid));
    }

    /// Leaving at once (`process::exit`, the terminal UI's second Ctrl-C) runs no `Drop`: the
    /// adb of a stream that reads a phone is ended first. Only this test's phone, as the
    /// others run in parallel.
    #[cfg(unix)]
    #[test]
    fn leaving_at_once_ends_the_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let pid = tmp.path().join("pid");
        let mut dev = endless(tmp.path(), &pid);
        dev.info.serial = "LEAVING".into();
        let mut source = dev.read_stream(&Cmd::new("tar")).unwrap();
        source.read_exact(&mut [0; 4]).unwrap();
        end_streams_of(|serial| serial == "LEAVING");
        assert!(!runs(&pid));
        drop(source);
    }

    /// adb before 35.0.1 ends with 0 when it loses the phone, whatever had arrived.
    #[cfg(unix)]
    #[test]
    fn an_old_adb_that_ends_with_0_is_asked_for_the_phone() {
        let cmd = Cmd::new("pm");
        for (version, asked) in [
            ("Version 34.0.5-10900879", true),
            ("Version 29.0.6-debian", true),
            ("something else", true),
            ("Version 35.0.1-11580240", false),
            ("Version 37.0.0-14910828", false),
        ] {
            for listed in ["", "S1 device\\n"] {
                let tmp = tempfile::tempdir().unwrap();
                let body = format!(
                    "if [ \"$1\" = version ]; then echo 'Android Debug Bridge version 1.0.41'; echo '{version}'; exit 0; fi\ncat >/dev/null; echo package:com.a"
                );
                let dev = scripted(tmp.path(), listed, &body);
                let lost = asked && listed.is_empty();
                let is_lost = |r: Result<CmdOutput>| match r {
                    Err(Error::DeviceGone(_)) => true,
                    Ok(out) => {
                        assert_eq!(out.code, 0);
                        false
                    }
                    Err(e) => panic!("{e}"),
                };
                assert_eq!(is_lost(dev.run(&cmd)), lost, "{version} {listed}");
                let sink = dev.write_stream(&cmd).unwrap();
                assert_eq!(is_lost(sink.finish()), lost, "{version} {listed}");
                let mut source = dev.read_stream(&cmd).unwrap();
                std::io::copy(&mut source, &mut std::io::sink()).unwrap();
                assert_eq!(is_lost(source.finish()), lost, "{version} {listed}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn root_is_found_through_adb_and_through_su() {
        let props = "[ro.build.version.sdk]: [34]\\n[ro.product.model]: [P]\\n[ro.product.manufacturer]: [G]\\n[ro.build.version.release]: [14]\\n[ro.product.cpu.abi]: [arm64-v8a]\\n";
        for (id, su, want) in [
            ("uid=0(root)", "exit 1", RootMode::Adbd),
            ("uid=2000(shell)", "echo 'uid=0(root)'", RootMode::Su),
            (
                "uid=2000(shell)",
                "echo 'Permission denied' >&2; exit 13",
                RootMode::None,
            ),
            ("uid=2000(shell)", "echo 'uid=2000(shell)'", RootMode::None),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let body = format!(
                "case \"$5\" in\n getprop) printf '{props}';;\n id) echo '{id}';;\n 'su -c id') {su};;\n *) exit 127;;\nesac"
            );
            let dev = scripted(tmp.path(), "S1 device\\n", &body);
            assert_eq!(dev.adb.open("S1").unwrap().info().root, want, "{id} {su}");
        }
    }

    /// A phone that hangs (or a root question nobody answers) must not hold up phonehop for
    /// ever.
    #[cfg(unix)]
    #[test]
    fn a_command_that_never_ends_is_given_up() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = scripted(tmp.path(), "S1 device\\n", "exec sleep 60");
        let start = Instant::now();
        let out = dev
            .run_with_timeout(&Cmd::new("su"), Duration::from_millis(200))
            .unwrap();
        assert_eq!((out.code, out.stderr.as_str()), (-1, "timed out"));
        for how in [RootMode::Adbd, RootMode::Su] {
            let root = dev.root_answers_within(how, Duration::from_millis(200));
            assert!(!root.unwrap(), "{how:?}");
        }
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[cfg(unix)]
    #[test]
    fn a_phone_that_is_plugged_in_again_is_noticed() {
        let tmp = tempfile::tempdir().unwrap();
        // The first look finds no phone, the second one a phone that is not ready.
        let listed = format!(
            "'; echo x >> '{0}/looks'; case $(wc -l < '{0}/looks') in *1) ;; *2) echo 'S1 offline';; *) echo 'S1 device';; esac; printf '",
            tmp.path().display()
        );
        let dev = scripted(tmp.path(), &listed, "exit 1");
        dev.wait_until_back(Duration::from_secs(60)).unwrap();
        let looks = std::fs::read_to_string(tmp.path().join("looks")).unwrap();
        assert_eq!(looks.lines().count(), 3);

        let other = scripted(tmp.path(), "S2 device\\n", "exit 1");
        let err = other
            .wait_until_back(Duration::from_millis(10))
            .unwrap_err();
        assert!(matches!(err, Error::DeviceGone(s) if s == "S1"));
    }

    #[test]
    #[ignore = "needs an emulator: set PHONEHOP_TEST_SERIAL"]
    fn real_device_probe_and_stream() {
        let serial = std::env::var("PHONEHOP_TEST_SERIAL").expect("PHONEHOP_TEST_SERIAL");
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

    /// `run_within` with a real adb (a stand-in): it ends at its limit with `None`, and a phone
    /// that adb no longer lists, or lists as offline, is a lost phone; a quick answer passes.
    #[cfg(unix)]
    #[test]
    fn run_within_ends_at_its_limit_and_tells_a_lost_phone_from_a_slow_one() {
        let limit = Duration::from_millis(300);
        let cmd = Cmd::new("content");
        for (listed, gone) in [("S1 device\\n", false), ("", true), ("S1 offline\\n", true)] {
            let tmp = tempfile::tempdir().unwrap();
            let dev = scripted(tmp.path(), listed, "exec sleep 30");
            let start = Instant::now();
            let r = dev.run_within(&cmd, limit);
            let took = start.elapsed();
            // Far below the 30 s of the command, with room for a busy computer, which starts
            // the stand-in slowly.
            assert!(took < Duration::from_secs(15), "{listed}: {took:?}");
            match gone {
                true => assert!(
                    matches!(&r, Err(Error::DeviceGone(s)) if s == "S1"),
                    "{listed}: {r:?}"
                ),
                false => assert!(matches!(&r, Ok(None)), "{listed}: {r:?}"),
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let dev = scripted(tmp.path(), "S1 device\\n", "echo Result: Bundle; exit 0");
        let out = dev
            .run_within(&cmd, Duration::from_secs(20))
            .unwrap()
            .unwrap();
        assert_eq!((out.code, out.text().trim()), (0, "Result: Bundle"));
        let dev = scripted(tmp.path(), "", "exit 255");
        assert!(matches!(
            dev.run_within(&cmd, limit),
            Err(Error::DeviceGone(_))
        ));
    }
}
