//! Fake phone: what can go wrong, once or from now on. Tests switch it on.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use super::{FakeDevice, Node, PARTIAL_MTIME};
use crate::device::CmdOutput;
use crate::device::cmd::Cmd;
use crate::{Error, Result};

/// How a stream ends before its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    /// The phone is gone, and adb says so.
    Gone,
    /// The command on the phone ends with this code; or adb does, and says no more.
    Exit(i32),
    /// Only for a restore: nobody notices, everything seems to be taken.
    Unnoticed,
    /// Only for a restore: the phone restarts, and tar ends before adb does.
    Restart,
}

/// See `FakeDevice::restarts_in_the_next_backup`.
#[derive(Debug, Clone, Copy)]
pub(super) struct StorageStop {
    /// So many files `tar -c` still reads.
    pub(super) files: usize,
    /// Android stops, too.
    pub(super) restart: bool,
    /// The storage is back after so many looks.
    pub(super) looks: u32,
}

/// A stream that ends after `after` bytes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Cut {
    pub(super) after: usize,
    pub(super) end: End,
}

/// The phone is lost while it puts a new file in place with Android stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostSwap {
    /// The command dies with the connection: Android stays stopped.
    Halfway,
    /// It goes on by itself, and is done after so many looks at the new file.
    DoneAfter(u32),
}

#[derive(Debug, Default)]
pub(super) struct Faults {
    pub(super) gone_for: u32,
    pub(super) stream_gone_for: u32,
    /// (command line, how often the phone is gone when it is sent)
    pub(super) gone_on: Option<(String, u32)>,
    pub(super) backup_cuts: VecDeque<Cut>,
    pub(super) storage_stop: Option<StorageStop>,
    /// So many looks at the shared storage still fail.
    pub(super) no_storage_for: u32,
    /// See `FakeDevice::takes_no_new_files_for`.
    pub(super) no_media_for: u32,
    /// See `FakeDevice::vanishes_while_listed`.
    pub(super) vanishes: Option<String>,
    /// See `FakeDevice::vanishes_after_listing`.
    pub(super) gone_after_listing: Option<String>,
    /// See `FakeDevice::find_also_says`.
    pub(super) find_says: Option<String>,
    /// See `FakeDevice::clock_jumps_ahead`.
    pub(super) clock_ahead: u64,
    pub(super) restore_cuts: VecDeque<Cut>,
    pub(super) restore_exit: Option<i32>,
    pub(super) fail_next_run: Option<(i32, String)>,
    /// (start of the command line, exit code, stdout, stderr)
    answer_next: Option<(String, i32, String, String)>,
    /// The phone runs this command line, and is gone before it can answer.
    lost_answer: Option<String>,
    /// (start of the command line, bytes of its answer that arrive, exit code)
    cut_answer: Option<(String, usize, i32)>,
    pub(super) tar_int_limit: Option<u64>,
    pub(super) stays_gone: bool,
    /// The next disconnect is a restart.
    pub(super) restarts: bool,
    /// So often `sys.boot_completed` is still empty after the restart.
    pub(super) starting_for: u32,
    /// `adb root` is over: root commands run as the shell user.
    pub(super) adb_root_lost: bool,
    /// See `FakeDevice::su_answers_once_unlocked`.
    pub(super) su_once_unlocked: bool,
    pub(super) swap: Option<LostSwap>,
    /// So many root commands still work, then no more.
    root_commands_left: Option<u32>,
    /// An old toybox: its tar does not know `--exclude`.
    pub(super) no_tar_exclude: bool,
    /// See `FakeDevice::has_the_kernel_of_android_9`.
    pub(super) shared_obb: bool,
    /// Exit code of every `tar -c` that finds its folder.
    pub(super) tar_exit: i32,
    /// Files that `tar -c` finds but cannot open.
    pub(super) unopenable: BTreeSet<String>,
    /// See `FakeDevice::kill_phonehop_at_the_next_tar_end`.
    pub(super) killed_at_tar_end: bool,
    /// See `FakeDevice::a_killed_adb_is_silent`.
    pub(super) killed_adb_is_silent: bool,
    /// `tar -x` on Android 9 and 10 gets only the first piece of a long name.
    pub(super) names_in_pieces: bool,
    /// Links that are deleted while the phone reads them.
    pub(super) vanishing_links: BTreeSet<String>,
    /// (path, what its last name really is)
    pub(super) raw_names: BTreeMap<String, Vec<u8>>,
    /// Files whose data is lost at the end of the next restore that writes them.
    pub(super) emptied: BTreeSet<String>,
    /// Files that an app adds a byte to when the next restore wrote them.
    pub(super) grown: BTreeSet<String>,
    /// The same as `emptied`, at the next gallery refresh.
    pub(super) emptied_by_refresh: BTreeSet<String>,
    /// (file, size that listings show for it)
    pub(super) old_sizes: BTreeMap<String, u64>,
    /// See `FakeDevice::grants_written_after`.
    pub(super) grant_write_delay: Option<Duration>,
    pub(super) write_stops: Option<String>,
    pub(super) commit_takes: Duration,
    pub(super) commit_lost: bool,
    /// After the next `start`, this many `settings` calls find no settings service yet.
    pub(super) settings_late: u32,
    pub(super) fail_xml2abx: bool,
    /// See `FakeDevice::refuses_usb_security_settings`.
    pub(super) usb_security_off: bool,
    /// An app the store updates (true) or the user removes (false) at the next `tar -c`.
    pub(super) app_change: Option<(String, bool)>,
    /// See `FakeDevice::lose_next_install_write_after`.
    pub(super) install_write_lost_after: Option<usize>,
    /// See `FakeDevice::lose_next_file_write_after`.
    pub(super) file_write_lost_after: Option<usize>,
    /// See `FakeDevice::saves_wifi_after`.
    pub(super) wifi_saved_after: Option<u32>,
    /// See `FakeDevice::media_scan_never_answers`.
    scan_hangs: bool,
    /// See `FakeDevice::media_scan_waits`.
    scan_waits: Vec<Option<Duration>>,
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

    /// The phone does what the next command that starts with `command` says, and is gone
    /// before it can answer.
    pub fn lose_the_answer_to(&self, command: &str) {
        self.state.lock().unwrap().faults.lost_answer = Some(command.into());
    }

    /// After a disconnect the phone does not come back within the wait.
    pub fn stay_gone(&self) {
        self.state.lock().unwrap().faults.stays_gone = true;
    }

    /// The next disconnect is a restart, and nobody unlocks the phone: adb is back at once,
    /// but shared storage and app data are still encrypted, and `adb root` is over.
    pub fn come_back_locked(&self) {
        self.state.lock().unwrap().faults.restarts = true;
    }

    /// The phone restarts during the next `tar -c`. Android stops the storage first and adb
    /// last: tar reads `files` files, names the others and ends by itself, and the phone still
    /// answers until somebody waits for it. Then it comes back locked.
    pub fn restarts_in_the_next_backup(&self, files: usize) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.restarts = true;
        faults.storage_stop = Some(StorageStop {
            files,
            restart: true,
            looks: u32::MAX,
        });
    }

    /// The same, but only the shared storage stops, and is back after `looks` looks. Android
    /// goes on and says that the phone is unlocked.
    pub fn storage_stops_in_the_next_backup(&self, files: usize, looks: u32) {
        self.state.lock().unwrap().faults.storage_stop = Some(StorageStop {
            files,
            restart: false,
            looks,
        });
    }

    /// The shared storage is not there for the first `looks` looks.
    pub fn has_no_storage_for(&self, looks: u32) {
        self.state.lock().unwrap().faults.no_storage_for = looks;
    }

    /// The phone has just started. Its shared storage can be read, but refuses new files until
    /// it was asked `questions` times for its media (Android 17 emulator, 2026-12-23: 1.2 to
    /// 1.5 s after RUNNING_UNLOCKED). Seen with the shell user; taken to be the same for root.
    pub fn takes_no_new_files_for(&self, questions: u32) {
        self.state.lock().unwrap().faults.no_media_for = questions;
    }

    /// The next listing of a folder that holds this file finds it gone half-way: an app (the
    /// gallery, a camera) deleted it. `stat` says it is missing, and `find` ends with 1.
    pub fn vanishes_while_listed(&self, path: &str) {
        self.state.lock().unwrap().faults.vanishes = Some(path.into());
    }

    /// The next listing of a folder that holds this file still has it; right after, an app
    /// deletes it.
    pub fn vanishes_after_listing(&self, path: &str) {
        self.state.lock().unwrap().faults.gone_after_listing = Some(path.into());
    }

    /// The next listing of the files of a folder also says this on stderr, and `find` ends
    /// with 1: a folder it may not read, a file that went away.
    pub fn find_also_says(&self, stderr: &str) {
        self.state.lock().unwrap().faults.find_says = Some(stderr.into());
    }

    /// The phone's clock jumps ahead by this many seconds, as when a phone just set up gets
    /// the time from the network. Files `tar` was still writing are dated by it.
    pub fn clock_jumps_ahead(&self, secs: u64) {
        self.state.lock().unwrap().faults.clock_ahead += secs;
    }

    /// The phone's clock now: see `clock_jumps_ahead`.
    pub(super) fn phone_now(&self) -> u64 {
        PARTIAL_MTIME + self.state.lock().unwrap().faults.clock_ahead
    }

    /// The phone was restarted some time ago, and nobody has unlocked it.
    pub fn lock(&self) {
        self.state.lock().unwrap().fs.locked = true;
    }

    /// The phone was restarted just now: the first `looks` looks find Android still starting.
    pub fn is_starting(&self, looks: u32) {
        self.state.lock().unwrap().sys.starting_for = looks;
    }

    /// A phone without a PIN: for the first `looks` looks after its start it is locked.
    pub fn unlocks_itself_after(&self, looks: u32) {
        let mut st = self.state.lock().unwrap();
        st.fs.locked = true;
        st.sys.unlocks_itself_after = Some(looks);
    }

    /// Asked for the state of its user, the phone gives this answer instead, so many times.
    pub fn is_unclear_about_its_user(&self, times: u32, code: i32, stdout: &str, stderr: &str) {
        let answer = Self::out(code, stdout, stderr);
        self.state.lock().unwrap().sys.unclear = (times, Some(answer));
    }

    /// After the PIN, so many looks find the phone still getting its files ready.
    pub fn unlocks_slowly(&self, looks: u32) {
        self.state.lock().unwrap().sys.unlocking_for = looks;
    }

    /// The root app of a phone without `adb root` cannot answer before the first unlock.
    pub fn su_answers_once_unlocked(&self) {
        self.state.lock().unwrap().faults.su_once_unlocked = true;
    }

    /// `adb root` ends, without a restart.
    pub fn end_adb_root(&self) {
        self.state.lock().unwrap().faults.adb_root_lost = true;
    }

    /// The phone is lost in the middle of the next swap (`framework::SWAP_SCRIPT`).
    pub fn lose_the_phone_in_the_swap(&self, how: LostSwap) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.swap = Some(how);
        faults.lost_answer = Some("sh -c 'trap ".into());
    }

    /// After the next restart, the first `looks` looks find Android still starting.
    pub fn starts_slowly(&self, looks: u32) {
        self.state.lock().unwrap().faults.starting_for = looks;
    }

    /// The user enters the PIN. A test can do this when a `Waiting` event asks for it.
    pub fn unlock(&self) {
        self.state.lock().unwrap().fs.locked = false;
    }

    /// The next `commands` root commands work. Then the user takes root away.
    pub fn root_ends_after(&self, commands: u32) {
        self.state.lock().unwrap().faults.root_commands_left = Some(commands);
    }

    /// Counts a root command; says whether it comes too late.
    pub(super) fn root_has_ended(&self) -> bool {
        let left = &mut self.state.lock().unwrap().faults.root_commands_left;
        match left {
            Some(0) => true,
            Some(n) => {
                *n -= 1;
                false
            }
            None => false,
        }
    }

    /// Someone runs `adb root` again after a restart.
    pub fn adb_root_again(&self) {
        self.state.lock().unwrap().faults.adb_root_lost = false;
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

    /// The next command that starts with `command` fails with this exit code and stderr, and
    /// prints nothing.
    pub fn fail_next(&self, command: &str, code: i32, stderr: &str) {
        self.answer_next(command, code, "", stderr);
    }

    /// The next command that starts with `command` ends with this exit code and prints this.
    pub fn answer_next(&self, command: &str, code: i32, stdout: &str, stderr: &str) {
        let answer = (command.into(), code, stdout.into(), stderr.into());
        self.state.lock().unwrap().faults.answer_next = Some(answer);
    }

    /// Only the first `bytes` bytes of the answer to the next command that starts with
    /// `command` arrive, and it ends with `code`: 255 from adb 35.0.1 on, 0 before.
    pub fn cut_next_answer_to(&self, command: &str, bytes: usize, code: i32) {
        self.state.lock().unwrap().faults.cut_answer = Some((command.into(), bytes, code));
    }

    fn cut(&self, backup: bool, after: usize, end: End) {
        let faults = &mut self.state.lock().unwrap().faults;
        let cuts = if backup {
            &mut faults.backup_cuts
        } else {
            &mut faults.restore_cuts
        };
        cuts.push_back(Cut { after, end });
    }

    // Streams. Calls queue up: the second one is for the stream after. They apply to every
    // `tar`, so to photos, APK files (backup only) and app data alike. A restore stream that is
    // not longer than `bytes` goes through whole, without a fault: check in the test that the
    // fault did happen. `usize::MAX` lets one stream pass on purpose.

    /// The next `tar -c` stream breaks after `bytes` bytes: the phone drops off.
    pub fn cut_next_backup_after(&self, bytes: usize) {
        self.cut(true, bytes, End::Gone);
    }

    /// The next `tar -c` stream just ends after `bytes` bytes, with exit `code`, and the phone
    /// answers the next command. 0: adb before 35.0.1 lost the phone and did not say so. What
    /// tar said before arrives.
    /// 137: tar was killed. 127: there is no tar.
    pub fn end_next_backup_after(&self, bytes: usize, code: i32) {
        self.cut(true, bytes, End::Exit(code));
    }

    /// The next `tar -x` stream takes `bytes` bytes, then the phone drops off: tar has
    /// extracted what arrived, and a file it was writing stays behind, cut short.
    pub fn cut_next_restore_after(&self, bytes: usize) {
        self.cut(false, bytes, End::Gone);
    }

    /// The next `tar -x` gives up after `bytes` bytes and exits with `code`. The file it was
    /// writing stays cut short; the phone stays connected.
    pub fn end_next_restore_after(&self, bytes: usize, code: i32) {
        self.cut(false, bytes, End::Exit(code));
    }

    /// Like `restarts_in_the_next_backup`, but during the next `tar -x`, after `bytes` bytes.
    pub fn restarts_in_the_next_restore(&self, bytes: usize) {
        self.state.lock().unwrap().faults.restarts = true;
        self.cut(false, bytes, End::Restart);
    }

    /// The phone is lost after it got `bytes` bytes of the next `tar -x` stream, and adb (one
    /// before 35.0.1) does not say so: it takes everything and exits with 0.
    pub fn lose_next_restore_after(&self, bytes: usize) {
        self.cut(false, bytes, End::Unnoticed);
    }

    /// The next `tar -x` extracts everything, then exits with `code` (like a bad entry).
    pub fn fail_next_restore_exit(&self, code: i32) {
        self.state.lock().unwrap().faults.restore_exit = Some(code);
    }

    /// `tar` on Android 9 and 10 gets sizes from 2 GiB on wrong. `bytes`, a power of two,
    /// takes the place of these 2 GiB, so that a test needs no such file.
    pub fn tar_miscounts_from(&self, bytes: u64) {
        assert!(bytes.is_power_of_two());
        self.state.lock().unwrap().faults.tar_int_limit = Some(bytes);
    }

    /// Behaves like a phone whose tar has no `--exclude`.
    pub fn no_tar_exclude(&self) {
        self.state.lock().unwrap().faults.no_tar_exclude = true;
    }

    /// An Android 10 on a kernel that is too old for obb files per user: they stay where
    /// Android 9 has them.
    pub fn has_the_kernel_of_android_9(&self) {
        self.state.lock().unwrap().faults.shared_obb = true;
    }

    pub fn set_tar_exit(&self, code: i32) {
        self.state.lock().unwrap().faults.tar_exit = code;
    }

    /// `tar -c` finds this file or folder but cannot open it: no permission, or it was just
    /// deleted. Tar on Android 9 and 10 has then sent the header of a file already, with a size
    /// but no data. Of a folder comes its own entry, and nothing that is in it.
    pub fn tar_cannot_open(&self, path: &str) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.unopenable.insert(path.into());
    }

    /// phonehop is killed (it panics) when it has read a `tar -c` to its end and is about to
    /// learn how it ended and what it said.
    pub fn kill_phonehop_at_the_next_tar_end(&self) {
        self.state.lock().unwrap().faults.killed_at_tar_end = true;
    }

    /// When phonehop gives up on a `tar -c`, adb is killed before anything tar said arrives.
    pub fn a_killed_adb_is_silent(&self) {
        self.state.lock().unwrap().faults.killed_adb_is_silent = true;
    }

    /// Whoever lists the long links finds this one, but it is deleted before its target is read.
    pub fn link_vanishes_while_read(&self, path: &str) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.vanishing_links.insert(path.into());
    }

    /// The next restore of this file seems to work, but leaves it empty, with the right date
    /// (seen once: Android 17 emulator, 2026-12-22).
    pub fn empty_after_restore(&self, path: &str) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.emptied.insert(path.into());
    }

    /// From now on names in a record of their own (over 100 bytes) reach the phone without
    /// their last byte at first. `tar -x` on Android 9 and 10 does not wait for the rest.
    pub fn long_names_arrive_in_pieces(&self) {
        self.state.lock().unwrap().faults.names_in_pieces = true;
    }

    /// The last name of this path is no valid text: `tar -c` sends these bytes for it.
    pub fn name_is_no_text(&self, path: &str, name: &[u8]) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.raw_names.insert(path.into(), name.into());
    }

    /// An app adds something to this file right after the next restore wrote it.
    pub fn grow_after_restore(&self, path: &str) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.grown.insert(path.into());
    }

    pub(super) fn grow_files(&self) {
        let st = &mut *self.state.lock().unwrap();
        let fs = &mut st.fs;
        st.faults.grown.retain(|path| match fs.get(path) {
            Some(Node::File { data, .. }) => {
                let (mut data, mtime) = (data.clone(), PARTIAL_MTIME);
                data.push(b'+');
                fs.put(path, Node::File { data, mtime }).is_err()
            }
            _ => true,
        });
    }

    /// Empties the files that such a fault names, as far as they exist.
    pub(super) fn empty_files(&self, which: impl Fn(&mut Faults) -> &mut BTreeSet<String>) {
        let st = &mut *self.state.lock().unwrap();
        let fs = &mut st.fs;
        which(&mut st.faults).retain(|path| match fs.get(path) {
            Some(Node::File { mtime, .. }) => {
                let (data, mtime) = (Vec::new(), *mtime);
                fs.put(path, Node::File { data, mtime }).is_err()
            }
            _ => true,
        });
    }

    /// Android's media scan never answers, as on an Android 11 emulator in CI once
    /// (2026-12-26): the command ends only when adb or phonehop gives up waiting. The scan goes
    /// on on the phone, and does what a gallery refresh does.
    pub fn media_scan_never_answers(&self) {
        self.state.lock().unwrap().faults.scan_hangs = true;
    }

    /// How long phonehop waited for each media scan that never answered: its own limit, or
    /// `None` for the 600 s of a short command.
    pub fn media_scan_waits(&self) -> Vec<Option<Duration>> {
        self.state.lock().unwrap().faults.scan_waits.clone()
    }

    /// `media_scan_never_answers`, and this command is the scan.
    pub(super) fn scan_hangs(&self, a: &[&str]) -> bool {
        let is_scan = a.starts_with(&["content", "call"]) && a.contains(&"scan_volume");
        is_scan && self.state.lock().unwrap().faults.scan_hangs
    }

    /// phonehop gave up on a scan that never answered after `limit`.
    pub(super) fn scan_given_up(&self, limit: Option<Duration>) {
        self.state.lock().unwrap().faults.scan_waits.push(limit);
        self.empty_files(|faults| &mut faults.emptied_by_refresh);
    }

    /// The next gallery refresh leaves this file empty, with the right date.
    pub fn empty_at_gallery_refresh(&self, path: &str) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.emptied_by_refresh.insert(path.into());
    }

    /// Listings show this size for a file, whatever is in it.
    pub fn list_old_size(&self, path: &str, size: u64) {
        let faults = &mut self.state.lock().unwrap().faults;
        faults.old_sizes.insert(path.into(), size);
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

    /// Like a Xiaomi phone with "USB debugging (Security settings)" off: the shell may not
    /// grant permissions or change settings (`pm grant`, `settings put` and `delete`).
    pub fn refuses_usb_security_settings(&self) {
        self.state.lock().unwrap().faults.usb_security_off = true;
    }

    /// The store updates this app while the next `tar -c` runs: it has a new version, in a
    /// new folder, and the old folder is gone.
    pub fn updates_app_at_next_read(&self, package: &str) {
        self.state.lock().unwrap().faults.app_change = Some((package.into(), true));
    }

    /// The user removes this app while the next `tar -c` runs.
    pub fn removes_app_at_next_read(&self, package: &str) {
        self.state.lock().unwrap().faults.app_change = Some((package.into(), false));
    }

    /// The phone is lost after it got `bytes` bytes of the next `pm install-write`, and adb (one
    /// before 35.0.1) does not say so: it takes everything and exits with 0. The phone is back
    /// at once; the cut APK never reached its install session.
    pub fn lose_next_install_write_after(&self, bytes: usize) {
        self.state.lock().unwrap().faults.install_write_lost_after = Some(bytes);
    }

    /// The same for the next file that phonehop writes as root (`root_shell::write_file`): the
    /// file has the first `bytes` bytes.
    pub fn lose_next_file_write_after(&self, bytes: usize) {
        self.state.lock().unwrap().faults.file_write_lost_after = Some(bytes);
    }

    /// Android writes a network it has just added to its Wi-Fi store some seconds later: here
    /// at the `looks`-th look at the store. `stop` loses what is not written by then (API 37
    /// emulator, 2026-12-22).
    pub fn saves_wifi_after(&self, looks: u32) {
        self.state.lock().unwrap().faults.wifi_saved_after = Some(looks);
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

    /// The answer a fault gives instead of the phone.
    pub(super) fn answer_of_fault(&self, line: &str) -> Option<CmdOutput> {
        let faults = &mut self.state.lock().unwrap().faults;
        if let Some((code, stderr)) = faults.fail_next_run.take() {
            return Some(Self::out(code, "", &stderr));
        }
        let (_, code, stdout, stderr) = faults
            .answer_next
            .take_if(|(command, ..)| line.starts_with(command.as_str()))?;
        Some(Self::out(code, stdout, &stderr))
    }

    /// What arrives of the phone's answer.
    pub(super) fn cut_answer(&self, line: &str, mut out: CmdOutput) -> Result<CmdOutput> {
        let faults = &mut self.state.lock().unwrap().faults;
        let lost = faults.lost_answer.take_if(|c| line.starts_with(c.as_str()));
        if lost.is_some() {
            return Err(Error::DeviceGone(self.info.serial.clone()));
        }
        if let Some((_, bytes, code)) = faults
            .cut_answer
            .take_if(|(command, ..)| line.starts_with(command.as_str()))
        {
            out.stdout.truncate(bytes);
            out.code = code;
        }
        Ok(out)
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
    use crate::fake_phone::FakeApp;
    use crate::model::phone::RootMode;
    use std::io::{Read, Write};

    const R: &str = "/storage/emulated/0";

    /// One photo of 2000 bytes: a folder's header, a file's header, the data.
    fn camera() -> FakeDevice {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/a.jpg"), &[3u8; 2_000], 5);
        d
    }

    fn read_photos(d: &FakeDevice) -> (Vec<u8>, Result<CmdOutput>) {
        let cmd = Cmd::new("tar").args(["-c", "-f", "-", "-C", R, "DCIM"]);
        let mut s = d.read_stream(&cmd).unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        (bytes, s.finish())
    }

    /// Sends a photo to an empty phone; says whether everything was taken.
    fn send_photos(d: &FakeDevice) -> (bool, Result<CmdOutput>) {
        let (bytes, _) = read_photos(&camera());
        let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", R]);
        let mut s = d.write_stream(&cmd).unwrap();
        (s.write_all(&bytes).is_ok(), s.finish())
    }

    fn photo_bytes(d: &FakeDevice) -> usize {
        d.file(&format!("{R}/DCIM/a.jpg")).map_or(0, |f| f.0.len())
    }

    #[test]
    fn a_backup_stream_breaks_at_any_byte() {
        let d = camera();
        let whole = read_photos(&d).0;
        for at in [0, 1, 512, 1_500, 4_000] {
            d.cut_next_backup_after(at);
            let (bytes, end) = read_photos(&d);
            assert!(bytes == whole[..at], "{at}");
            assert!(matches!(end, Err(Error::DeviceGone(_))), "{at}");
        }
        let (bytes, end) = read_photos(&d);
        assert!(bytes == whole && end.unwrap().code == 0);
    }

    #[test]
    fn a_backup_stream_can_end_early_without_a_word() {
        let d = camera();
        let whole = read_photos(&d).0;
        d.end_next_backup_after(512, 0);
        d.end_next_backup_after(0, 137);
        let (bytes, end) = read_photos(&d);
        assert!(bytes == whole[..512]);
        assert_eq!(end.unwrap().code, 0);
        let (bytes, end) = read_photos(&d);
        assert_eq!((bytes.len(), end.unwrap().code), (0, 137));
        assert!(d.run(&Cmd::new("id")).is_ok(), "the phone is still there");
    }

    #[test]
    fn a_restore_stream_breaks_with_the_phone_or_without_it() {
        let d = FakeDevice::android(34);
        d.end_next_restore_after(2 * 512 + 1_000, 2);
        let (taken, end) = send_photos(&d);
        assert_eq!((taken, end.unwrap().code), (false, 2));
        assert_eq!(photo_bytes(&d), 1_000);

        d.cut_next_restore_after(2 * 512 + 500);
        let (taken, end) = send_photos(&d);
        assert!(!taken && matches!(end, Err(Error::DeviceGone(_))));
        assert_eq!(photo_bytes(&d), 500);
    }

    #[test]
    fn a_lost_restore_stream_can_look_like_a_success() {
        let d = FakeDevice::android(34);
        d.lose_next_restore_after(0);
        let (taken, end) = send_photos(&d);
        assert_eq!((taken, end.unwrap().code), (true, 0));
        assert_eq!(photo_bytes(&d), 0);
        let (taken, end) = send_photos(&d);
        assert_eq!((taken, end.unwrap().code), (true, 0));
        assert_eq!(photo_bytes(&d), 2_000);
    }

    #[test]
    fn an_answer_can_be_cut_or_refused() {
        let d = camera();
        d.put_file(&format!("{R}/DCIM/b.jpg"), b"b", 5);
        let ls = Cmd::new("ls").args(["-1a", &format!("{R}/DCIM")]);
        d.cut_next_answer_to("ls ", 6, 255);
        assert_eq!(d.run(&Cmd::new("id")).unwrap().code, 0);
        let out = d.run(&ls).unwrap();
        assert_eq!((out.code, out.text().as_str()), (255, "a.jpg\n"));
        d.fail_next("ls -1a", 1, "Permission denied");
        assert_eq!(d.run(&Cmd::new("id")).unwrap().code, 0);
        let out = d.run(&ls).unwrap();
        assert_eq!((out.code, out.text().as_str()), (1, ""));
        assert_eq!(out.stderr, "Permission denied");
        assert!(d.run(&ls).unwrap().text().contains("b.jpg"));
    }

    #[test]
    fn a_small_size_can_stand_for_2_gib() {
        let d = FakeDevice::android(29);
        d.tar_miscounts_from(1_024);
        let _ = send_photos(&d);
        assert_eq!(photo_bytes(&d), 0, "2000 is a negative number for this tar");
        d.tar_miscounts_from(2_048);
        let _ = send_photos(&d);
        assert_eq!(photo_bytes(&d), 2_000);
    }

    #[test]
    fn a_phone_that_restarted_is_locked_and_has_lost_the_root_of_adb() {
        for (root, keeps_root) in [(RootMode::Adbd, false), (RootMode::Su, true)] {
            let d = camera().with_root(root);
            d.install_app(FakeApp::new("com.x", 1));
            let ls = |path: &str| {
                let cmd = Cmd::new("ls").args(["-1a", path]);
                d.run(&if path.starts_with(R) { cmd } else { cmd.root() })
                    .unwrap()
            };
            d.come_back_locked();
            d.disconnect_next(1);
            assert!(d.run(&Cmd::new("id")).is_err());
            d.wait_until_back(Duration::ZERO).unwrap();

            // What is encrypted with the PIN is not there, whoever asks.
            // The storage itself looks empty, and nothing can be put there.
            assert_eq!((ls(R).code, ls(R).text().as_str()), (0, ".\n..\n"));
            let photos = ls(&format!("{R}/DCIM"));
            assert_eq!(photos.code, 1);
            assert!(photos.stderr.contains("No such file or directory"));
            let mkdir = Cmd::new("mkdir").args(["-p", &format!("{R}/new")]);
            assert!(d.run(&mkdir).unwrap().stderr.contains("Permission denied"));
            assert_eq!(user_state(&d), "RUNNING_LOCKED");
            assert_ne!(ls("/data/data/com.x").code, 0);
            // An archive that is whole, with nothing in it (Android 17, 2026-12-22).
            let (bytes, end) = read_photos(&d);
            assert_eq!((bytes.len(), end.unwrap().code), (1_024, 1));
            assert_eq!(send_photos(&d).1.unwrap().code, 1);
            let du = Cmd::new("du").args(["-s", "-k", R]);
            assert_eq!(d.run(&du).unwrap().text(), format!("0\t{R}\n"));
            // The rest is.
            assert_eq!(ls("/data/user_de/0/com.x").code == 0, keeps_root);
            let list = Cmd::new("pm").args(["list", "packages"]);
            assert!(d.run(&list).unwrap().text().contains("com.x"));
            let id = d.run(&Cmd::new("id")).unwrap().text();
            assert!(id.contains("uid=2000"), "{id}");

            d.unlock();
            assert_eq!(user_state(&d), "RUNNING_UNLOCKED");
            assert!(ls(R).text().contains("DCIM"));
            assert_eq!(photo_bytes(&d), 2_000, "nothing was lost");
            assert_eq!(ls("/data/data/com.x").code == 0, keeps_root);
            d.adb_root_again();
            assert_eq!(ls("/data/data/com.x").code, 0);
        }
    }

    fn user_state(d: &FakeDevice) -> String {
        let cmd = Cmd::new("am").args(["get-started-user-state", "0"]);
        d.run(&cmd).unwrap().text().trim().to_string()
    }

    #[test]
    fn only_the_next_disconnect_is_a_restart() {
        let d = camera();
        d.come_back_locked();
        d.wait_until_back(Duration::ZERO).unwrap();
        d.unlock();
        d.wait_until_back(Duration::ZERO).unwrap();
        assert!(!read_photos(&d).0.is_empty());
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
