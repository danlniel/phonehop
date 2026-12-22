//! Fake phone: what can go wrong, once or from now on. Tests switch it on.

use std::collections::VecDeque;
use std::time::Duration;

use super::FakeDevice;
use crate::device::cmd::Cmd;
use crate::{Error, Result};

#[derive(Debug, Default)]
pub(super) struct Faults {
    pub(super) gone_for: u32,
    pub(super) stream_gone_for: u32,
    /// (command line, how often the phone is gone when it is sent)
    pub(super) gone_on: Option<(String, u32)>,
    pub(super) cut_restore_after: VecDeque<usize>,
    pub(super) restore_exit: Option<i32>,
    pub(super) fail_next_run: Option<(i32, String)>,
    pub(super) stays_gone: bool,
    /// An old toybox: its tar does not know `--exclude`.
    pub(super) no_tar_exclude: bool,
    /// Exit code of every `tar -c` that finds its folder.
    pub(super) tar_exit: i32,
    /// See `FakeDevice::grants_written_after`.
    pub(super) grant_write_delay: Option<Duration>,
    pub(super) write_stops: Option<String>,
    pub(super) commit_takes: Duration,
    pub(super) commit_lost: bool,
    /// After the next `start`, this many `settings` calls find no settings service yet.
    pub(super) settings_late: u32,
    pub(super) fail_xml2abx: bool,
}

impl FakeDevice {
    pub fn disconnect_next(&self, calls: u32) {
        self.state.lock().unwrap().faults.gone_for = calls;
    }

    /// Like `disconnect_next`, but only streams fail (short commands still work).
    pub fn disconnect_next_stream(&self, streams: u32) {
        self.state.lock().unwrap().faults.stream_gone_for = streams;
    }

    /// The phone is gone the next `times` times exactly this command is sent.
    pub fn disconnect_on(&self, command: &str, times: u32) {
        self.state.lock().unwrap().faults.gone_on = Some((command.into(), times));
    }

    /// After a disconnect the phone does not come back within the wait.
    pub fn stay_gone(&self) {
        self.state.lock().unwrap().faults.stays_gone = true;
    }

    /// The phone is back (after `stay_gone` / a disconnect).
    pub fn come_back(&self) {
        let mut st = self.state.lock().unwrap();
        st.faults.stays_gone = false;
        st.faults.gone_for = 0;
        st.faults.stream_gone_for = 0;
    }

    /// The next short command fails with this exit code and stderr, and prints nothing.
    pub fn fail_next_run(&self, code: i32, stderr: &str) {
        self.state.lock().unwrap().faults.fail_next_run = Some((code, stderr.into()));
    }

    /// The next `tar -x` stream takes `bytes` bytes, then the phone drops off: tar has
    /// extracted what arrived, and a file it was writing stays behind, cut short.
    /// Calls queue up: the second one applies to the stream after.
    pub fn cut_next_restore_after(&self, bytes: usize) {
        self.state
            .lock()
            .unwrap()
            .faults
            .cut_restore_after
            .push_back(bytes);
    }

    /// The next `tar -x` extracts everything, then exits with `code` (like a bad entry).
    /// Together with `cut_next_restore_after`, tar stops at that byte (the file it was
    /// writing stays cut short) and exits with `code`; the phone stays connected.
    pub fn fail_next_restore_exit(&self, code: i32) {
        self.state.lock().unwrap().faults.restore_exit = Some(code);
    }

    /// Behaves like a phone whose tar has no `--exclude`.
    pub fn no_tar_exclude(&self) {
        self.state.lock().unwrap().faults.no_tar_exclude = true;
    }

    pub fn set_tar_exit(&self, code: i32) {
        self.state.lock().unwrap().faults.tar_exit = code;
    }

    /// The package manager writes a grant to disk `delay` after it is made, and `stop`
    /// loses grants not written yet (API 31 on CI, API 37 emulator, 2026-12-22: a restart
    /// a few seconds after `pm grant` left the app with no granted permission).
    pub fn grants_written_after(&self, delay: std::time::Duration) {
        self.state.lock().unwrap().faults.grant_write_delay = Some(delay);
    }

    /// Every `install-commit` answers only after `time`, like a phone that asks its user.
    pub fn install_commits_take(&self, time: std::time::Duration) {
        self.state.lock().unwrap().faults.commit_takes = time;
    }

    /// The phone is lost while the next `install-commit` runs, after its time.
    pub fn lose_next_install_commit(&self) {
        self.state.lock().unwrap().faults.commit_lost = true;
    }

    /// The next `install-write` stops reading at once and answers this.
    pub fn stop_next_install_write(&self, answer: &str) {
        self.state.lock().unwrap().faults.write_stops = Some(answer.into());
    }

    /// The next `xml2abx -i` fails (and leaves its file as it was).
    pub fn fail_next_xml2abx(&self) {
        self.state.lock().unwrap().faults.fail_xml2abx = true;
    }

    /// After the next `start`, the package manager answers before the settings provider is
    /// installed: the first `calls` settings commands find no settings service (API 37
    /// emulator, 2026-12-22: `pm path android` worked while `settings` said "Can't find
    /// service: settings" and `dumpsys package` printed only an exception).
    pub fn settings_late_after_start(&self, calls: u32) {
        self.state.lock().unwrap().faults.settings_late = calls;
    }

    /// Records the command and simulates a disconnect if one is pending.
    pub(super) fn enter(&self, cmd: &Cmd) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        let line = cmd.render_for(self.info.root);
        st.log.push(line.clone());
        if let Some((on, times)) = st.faults.gone_on.as_mut() {
            if *on == line && *times > 0 {
                *times -= 1;
                return Err(Error::DeviceGone(self.info.serial.clone()));
            }
        }
        if st.faults.gone_for > 0 {
            st.faults.gone_for -= 1;
            return Err(Error::DeviceGone(self.info.serial.clone()));
        }
        Ok(())
    }

    pub(super) fn enter_stream(&self, cmd: &Cmd) -> Result<()> {
        {
            let mut st = self.state.lock().unwrap();
            if st.faults.stream_gone_for > 0 {
                st.faults.stream_gone_for -= 1;
                st.log.push(cmd.render_for(self.info.root));
                return Err(Error::DeviceGone(self.info.serial.clone()));
            }
        }
        self.enter(cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;

    const R: &str = "/storage/emulated/0";

    #[test]
    fn a_cut_restore_with_an_exit_code_fails_and_the_phone_stays() {
        let d = FakeDevice::android(34);
        d.put_dir(&format!("{R}/DCIM"), 1);
        let mut tar = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(2_000);
        h.set_mode(0o660);
        h.set_mtime(5);
        tar.append_data(&mut h, "DCIM/a.jpg", [3u8; 2_000].as_slice())
            .unwrap();
        let bytes = tar.into_inner().unwrap();
        d.cut_next_restore_after(512 + 1_000);
        d.fail_next_restore_exit(2);
        let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", R]);
        let mut s = d.write_stream(&cmd).unwrap();
        assert!(s.write_all(&bytes).is_err());
        let out = s.finish().unwrap();
        assert_eq!(out.code, 2);
        assert_eq!(d.file(&format!("{R}/DCIM/a.jpg")).unwrap().0.len(), 1_000);
        assert!(d.run(&Cmd::new("id")).is_ok());
    }

    #[test]
    fn disconnect_then_back() {
        let d = FakeDevice::android(34);
        d.disconnect_next(1);
        assert!(matches!(
            d.run(&Cmd::new("id")),
            Err(crate::Error::DeviceGone(_))
        ));
        d.wait_until_back(std::time::Duration::from_secs(1))
            .unwrap();
        assert!(d.run(&Cmd::new("id")).is_ok());
    }
}
