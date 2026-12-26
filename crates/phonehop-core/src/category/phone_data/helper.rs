//! phonehop's helper: a small program (`helper/`) that adb's shell runs on the phone, because
//! only Android code can read and write its content providers in full. It is a temporary file,
//! never an installed app.

use std::io::{BufRead, BufReader, Read, Write};

use serde::Deserialize;
use serde_json::Value;

use crate::checksum::sha256;
use crate::device::cmd::Cmd;
use crate::device::framework::is_usable;
use crate::device::{CmdOutput, Device, SourceStream, app_ops, root_shell};
use crate::journal::{Change, Entry, Journal, PHONE_TEMP_ROOT, undo_now};
use crate::model::category::CategoryId;
use crate::stop::StopFlag;
use crate::{Error, Result};

const DEX: &[u8] = include_bytes!("../../../../../helper/helper.dex");
pub const DEX_ON_PHONE: &str = "/data/local/tmp/phonehop/helper.dex";

/// Starts the helper: `$1` is its file, the rest are its arguments.
pub const START: &str =
    "export CLASSPATH=\"$1\"; shift; exec app_process /system/bin org.phonehop.helper.Main \"$@\"";

/// Lets adb's shell write messages without being the messaging app.
pub const WRITE_SMS: &str = "WRITE_SMS";
/// Android 17: also shows messages that only the messaging app may see.
pub const READ_RESTRICTED: &str = "READ_RESTRICTED_MESSAGES";

/// The user's words for a phone that ignores or refuses `WRITE_SMS`.
pub const NO_MESSAGES: &str = "This phone doesn't let phonehop write messages. On a Xiaomi, turn on \"USB debugging (Security settings)\" in the Developer options, then run this again.";

/// Longer lines are not from the helper: the largest is a contact with a very long note.
const LONGEST_LINE: u64 = 16 * 1024 * 1024;
/// The helper leaves larger attachments out.
const MOST_BYTES: u64 = 64 * 1024 * 1024;

/// What an import wrote.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
pub struct Answer {
    pub written: u64,
    pub failed: u64,
    /// The first reasons, in Android's words.
    pub why: Vec<String>,
    /// Contacts among the written ones whose photo Android could not take.
    #[serde(default)]
    pub without_photo: u64,
}

/// Sends one line, and the bytes that belong to it.
pub type Send<'a> = dyn FnMut(&Value, &[u8]) -> Result<()> + 'a;

pub struct Helper<'a> {
    dev: &'a dyn Device,
    journal: &'a Journal,
    stop: StopFlag,
}

impl<'a> Helper<'a> {
    pub fn new(dev: &'a dyn Device, journal: &'a Journal) -> Self {
        Helper {
            dev,
            journal,
            stop: StopFlag::default(),
        }
    }

    /// When `flag` is set, an import ends with `Error::Stopped` before its next entry.
    pub fn stops_on(mut self, flag: StopFlag) -> Self {
        self.stop = flag;
        self
    }

    pub fn dev(&self) -> &'a dyn Device {
        self.dev
    }

    /// Notes a change in the journal, unless an earlier try did: that entry knows the state
    /// before.
    fn note(&self, change: Change, same: impl Fn(&Change) -> bool) -> Result<()> {
        let serial = &self.dev.info().serial;
        let open = self.journal.pending(serial)?;
        if !open.iter().any(|e| same(&e.change)) {
            self.journal.record(serial, change)?;
        }
        Ok(())
    }

    /// Puts the helper on the phone, unless it is there. Can run again after a lost phone. The
    /// journal names the whole folder: Android 9 puts a compiled copy beside the file.
    fn ensure(&self) -> Result<()> {
        let folder = Change::PhoneTemp {
            path: PHONE_TEMP_ROOT.into(),
        };
        self.note(folder.clone(), |c| *c == folder)?;
        let sum = Cmd::new("sha256sum").arg(DEX_ON_PHONE);
        if self.dev.run(&sum)?.text().starts_with(&sha256(DEX)) {
            return Ok(());
        }
        let mkdir = Cmd::new("mkdir").args(["-p", PHONE_TEMP_ROOT]);
        self.dev.run(&mkdir)?.check(&mkdir)?;
        root_shell::write_shell_file(self.dev, DEX_ON_PHONE, DEX)
    }

    fn command(what: &str, kind: CategoryId, files: bool) -> Cmd {
        let cmd = Cmd::new("sh").args(["-c", START, "sh", DEX_ON_PHONE, what, kind.id()]);
        if files { cmd } else { cmd.arg("no-files") }
    }

    /// Reads everything of one kind. `read` has to take every line. `files`: with photos and
    /// attachments.
    pub fn export<T>(
        &self,
        kind: CategoryId,
        files: bool,
        read: impl FnOnce(&mut Lines) -> Result<T>,
    ) -> Result<T> {
        self.ensure()?;
        let stream = self
            .dev
            .read_stream(&Self::command("export", kind, files))?;
        let mut lines = Lines {
            from: BufReader::new(stream),
            ended: false,
            cut: false,
        };
        let result = read(&mut lines);
        let (ended, cut) = (lines.ended, lines.cut);
        let stream = lines.from.into_inner();
        match result {
            Ok(value) if ended => {
                stream.finish()?;
                Ok(value)
            }
            // The reason is ours, such as a full disk; unless the phone went away, too.
            Err(e) if !cut => match stream.abandon() {
                Err(gone @ Error::DeviceGone(_)) => Err(gone),
                _ => Err(e),
            },
            _ => Err(self.died(stream.finish()?)),
        }
    }

    /// Writes entries of one kind: all that `fill` sends. Entries that arrived before a lost
    /// phone or an error are on the phone.
    pub fn import(
        &self,
        kind: CategoryId,
        fill: impl FnOnce(&mut Send) -> Result<()>,
    ) -> Result<Answer> {
        #[derive(Deserialize)]
        struct End {
            end: Answer,
        }
        self.ensure()?;
        let mut sink = self
            .dev
            .write_stream(&Self::command("import", kind, true))?;
        let filled = fill(&mut |line, bytes| {
            // A part belongs to the message before it.
            if self.stop.is_set() && line.get("part").is_none() {
                return Err(Error::Stopped);
            }
            let mut out = serde_json::to_vec(line)?;
            out.push(b'\n');
            out.extend_from_slice(bytes);
            Ok(sink.write_all(&out)?)
        });
        let answer = sink.finish();
        // After a broken pipe the phone's answer says why.
        let sent_all = match filled {
            Err(e) if !e.is_broken_pipe() => return Err(e),
            filled => filled.is_ok(),
        };
        let out = answer?;
        let text = out.text();
        let last = text.trim_end().rsplit('\n').next().unwrap_or_default();
        match serde_json::from_str::<End>(last) {
            Ok(e) if sent_all => Ok(e.end),
            _ => Err(self.died(out)),
        }
    }

    /// The helper ended without its last line.
    fn died(&self, out: CmdOutput) -> Error {
        // 255 is adb's own, and adb before 35.0.1 ends with 0 when it loses the phone. The
        // helper ends with 0 only after its last line.
        if matches!(out.code, 0 | 255) {
            return Error::DeviceGone(self.dev.info().serial.clone());
        }
        // Android may have said something before the helper did.
        let said = out.stderr.lines().map(str::trim).rfind(|l| !l.is_empty());
        let why = said.unwrap_or("no reason given");
        self.refused(format!("phonehop's helper stopped on the phone: {why}"))
    }

    /// The phone did not do it, in these words; unless it only restarts, or is still locked.
    /// Then nothing works yet, and the job waits as for a lost phone.
    fn refused(&self, why: String) -> Error {
        match is_usable(self.dev) {
            Ok(true) => Error::Phone(why),
            Ok(false) => Error::DeviceGone(self.dev.info().serial.clone()),
            Err(e) => e,
        }
    }

    /// Lets adb's shell do `op` until `clean_up`.
    pub fn allow(&self, op: &str) -> Result<()> {
        match self.set_allowed(op) {
            Ok(true) => Ok(()),
            Ok(false) | Err(Error::Command { .. }) => Err(self.refused(NO_MESSAGES.into())),
            Err(e) => Err(e),
        }
    }

    /// Whether the phone says afterwards that it is allowed.
    fn set_allowed(&self, op: &str) -> Result<bool> {
        let (dev, package) = (self.dev, app_ops::SHELL);
        let old = app_ops::get(dev, package, op)?;
        if old == "allow" {
            return Ok(true); // from the start, or by an earlier try, which noted it
        }
        let change = Change::AppOp {
            package: package.into(),
            op: op.into(),
            old,
        };
        self.note(
            change,
            |c| matches!(c, Change::AppOp { op: noted, .. } if noted == op),
        )?;
        app_ops::set(dev, package, op, "allow")?;
        Ok(app_ops::get(dev, package, op)? == "allow")
    }

    /// What there is to take back on this phone.
    fn open(&self) -> Result<Vec<Entry>> {
        let mut open = self.journal.pending(&self.dev.info().serial)?;
        open.retain(|e| match &e.change {
            Change::AppOp { .. } => true,
            Change::PhoneTemp { path } => path == PHONE_TEMP_ROOT,
            _ => false,
        });
        Ok(open)
    }

    /// Whether `clean_up` has something to do.
    pub fn has_open(&self) -> Result<bool> {
        Ok(!self.open()?.is_empty())
    }

    /// Takes everything back: the app ops, then the helper's folder. Can run again.
    pub fn clean_up(&self) -> Result<()> {
        let mut open = self.open()?;
        open.sort_by_key(|e| matches!(e.change, Change::PhoneTemp { .. }));
        for e in open {
            undo_now(self.dev, self.journal, e.id)?;
        }
        Ok(())
    }
}

/// The helper's answer, line by line.
pub struct Lines {
    from: BufReader<Box<dyn SourceStream>>,
    ended: bool,
    /// It ended before its last line. The error is only a stand-in for the true one, which
    /// `export` gets from the stream.
    cut: bool,
}

impl Lines {
    /// None after the last one.
    pub fn line(&mut self) -> Result<Option<Value>> {
        if self.ended {
            return Ok(None);
        }
        let mut line = Vec::new();
        self.from
            .by_ref()
            .take(LONGEST_LINE)
            .read_until(b'\n', &mut line)?;
        if line.len() as u64 == LONGEST_LINE {
            return Err(Error::Parse(
                "a line of phonehop's helper is too long".into(),
            ));
        }
        if line.pop() != Some(b'\n') {
            return Err(self.cut_short());
        }
        let value: Value = serde_json::from_slice(&line)
            .map_err(|_| Error::Parse("a line of phonehop's helper is not JSON".into()))?;
        self.ended = value.get("end").is_some();
        Ok((!self.ended).then_some(value))
    }

    /// The `n` bytes that belong to the last line.
    pub fn bytes(&mut self, n: u64) -> Result<Vec<u8>> {
        if n > MOST_BYTES {
            return Err(Error::Parse(
                "a file from phonehop's helper is too large".into(),
            ));
        }
        let mut data = Vec::new();
        self.from.by_ref().take(n).read_to_end(&mut data)?;
        if data.len() as u64 != n {
            return Err(self.cut_short());
        }
        Ok(data)
    }

    fn cut_short(&mut self) -> Error {
        self.cut = true;
        Error::Parse("the answer of phonehop's helper was cut".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::helper_process::PROCESS;
    use crate::fake_phone::{FakeDevice, PhoneData};
    use crate::journal::recover;
    use serde_json::json;

    fn call(n: u64) -> Value {
        json!({"number": format!("+1555{n:07}"), "date": n, "type": 1, "duration": 3})
    }

    fn phone_with_calls(calls: &[u64]) -> FakeDevice {
        let dev = FakeDevice::android(34);
        dev.set_phone_data(PhoneData {
            calls: calls.iter().map(|n| call(*n)).collect(),
            ..PhoneData::default()
        });
        dev
    }

    fn with<T>(dev: &FakeDevice, f: impl FnOnce(&Helper, &Journal) -> T) -> T {
        let tmp = tempfile::tempdir().unwrap();
        let journal = Journal::new(tmp.path());
        f(&Helper::new(dev, &journal), &journal)
    }

    fn open(journal: &Journal, dev: &FakeDevice) -> Vec<Change> {
        let open = journal.pending(&dev.info().serial).unwrap();
        open.into_iter().map(|e| e.change).collect()
    }

    fn numbers(h: &Helper) -> Result<Vec<u64>> {
        h.export(CategoryId::Calls, true, |lines| {
            let mut all = Vec::new();
            while let Some(line) = lines.line()? {
                all.push(line["row"]["date"].as_u64().unwrap());
            }
            Ok(all)
        })
    }

    fn add_calls(h: &Helper, calls: &[u64]) -> Result<Answer> {
        h.import(CategoryId::Calls, |send| {
            calls
                .iter()
                .try_for_each(|n| send(&json!({"row": call(*n)}), &[]))
        })
    }

    #[test]
    fn rows_come_and_go_and_nothing_stays_on_the_phone() {
        let dev = phone_with_calls(&[1, 2]);
        with(&dev, |h, journal| {
            assert_eq!(numbers(h).unwrap(), [1, 2]);
            assert!(dev.exists(DEX_ON_PHONE));
            let answer = add_calls(h, &[3]).unwrap();
            assert_eq!((answer.written, answer.failed), (1, 0));
            assert_eq!(numbers(h).unwrap(), [1, 2, 3]);
            let sent = dev.log().iter().filter(|l| l.contains("cat >")).count();
            assert_eq!(sent, 1);
            h.clean_up().unwrap();
            assert!(!dev.exists(DEX_ON_PHONE));
            assert_eq!(open(journal, &dev), []);
        });
    }

    #[test]
    fn a_cut_answer_is_a_lost_phone_and_a_dead_helper_says_why() {
        let dev = phone_with_calls(&[1]);
        with(&dev, |h, _| {
            dev.cut_next_export();
            assert!(matches!(numbers(h), Err(Error::DeviceGone(_))));
            // What Android itself prints comes before the helper's own last line.
            dev.helper_dies("WARNING: linker: odd\nSecurityException: no READ_CALL_LOG\n");
            let e = numbers(h).unwrap_err();
            assert!(matches!(e, Error::Phone(_)), "{e:?}");
            assert_eq!(
                e.to_string(),
                "phonehop's helper stopped on the phone: SecurityException: no READ_CALL_LOG"
            );
            dev.helper_dies("SecurityException: no WRITE_CALL_LOG\n");
            let e = add_calls(h, &[4]).unwrap_err().to_string();
            assert!(e.ends_with("SecurityException: no WRITE_CALL_LOG"), "{e}");
            dev.lose_import_after(1);
            assert!(matches!(add_calls(h, &[5, 6]), Err(Error::DeviceGone(_))));
            assert_eq!(numbers(h).unwrap(), [1, 5], "what arrived is there");
        });
    }

    /// The helper took the end of what arrived for the end of all, and answers as if that was
    /// everything. The rest never left the computer, so it is not done.
    #[test]
    fn an_answer_after_a_broken_pipe_is_no_success() {
        let dev = phone_with_calls(&[]);
        with(&dev, |h, _| {
            dev.break_next_import_after(1);
            let e = add_calls(h, &[1, 2]);
            assert!(matches!(e, Err(Error::DeviceGone(_))), "{e:?}");
            assert_eq!(numbers(h).unwrap(), [1]);
        });
    }

    /// A phone that restarted and is locked has no providers yet. That is no fault of the phone,
    /// and the job waits for it as for a lost one.
    #[test]
    fn a_locked_phone_is_waited_for_and_not_blamed() {
        let dev = phone_with_calls(&[1]);
        with(&dev, |h, _| {
            dev.lock();
            assert!(matches!(numbers(h), Err(Error::DeviceGone(_))));
            assert!(matches!(add_calls(h, &[2]), Err(Error::DeviceGone(_))));
            dev.refuses_app_ops();
            assert!(matches!(h.allow(WRITE_SMS), Err(Error::DeviceGone(_))));
            dev.unlock();
            assert_eq!(numbers(h).unwrap(), [1]);
        });
    }

    /// The one thing that phonehop deletes for the helper is this folder, whatever is in it:
    /// never a path from a phone's answer, and nothing above it.
    #[test]
    fn exactly_the_helpers_folder_is_deleted() {
        for sdk in [28, 34, 37] {
            let dev = FakeDevice::android(sdk);
            with(&dev, |h, _| {
                h.export(CategoryId::Contacts, true, |lines| {
                    while lines.line()?.is_some() {}
                    Ok(())
                })
                .unwrap();
                assert_eq!(dev.exists("/data/local/tmp/phonehop/oat"), sdk == 28);
                h.clean_up().unwrap();
            });
            let log = dev.log();
            let deletes: Vec<&String> = log.iter().filter(|l| l.contains("rm ")).collect();
            assert_eq!(deletes, ["rm -rf /data/local/tmp/phonehop"], "{sdk}");
            assert!(!dev.exists("/data/local/tmp/phonehop"), "{sdk}");
        }
    }

    /// A push that broke leaves a cut file. The next try sends it whole, and one entry in the
    /// journal is enough.
    #[test]
    fn a_helper_that_arrived_cut_is_sent_again() {
        let dev = phone_with_calls(&[1]);
        with(&dev, |h, journal| {
            dev.lose_next_file_write_after(5);
            assert!(matches!(numbers(h), Err(Error::DeviceGone(_))));
            assert_eq!(dev.file(DEX_ON_PHONE).unwrap().0.len(), 5);
            assert_eq!(numbers(h).unwrap(), [1]);
            assert_eq!(dev.file(DEX_ON_PHONE).unwrap().0, DEX);
            assert_eq!(open(journal, &dev).len(), 1);
        });
    }

    /// Left there by a run whose journal is gone: it is removed all the same.
    #[test]
    fn a_helper_that_was_there_already_is_removed_too() {
        let dev = phone_with_calls(&[1]);
        dev.put_file(DEX_ON_PHONE, DEX, 1);
        with(&dev, |h, _| {
            assert_eq!(numbers(h).unwrap(), [1]);
            assert!(!dev.log().iter().any(|l| l.contains("cat >")), "not sent");
            h.clean_up().unwrap();
            assert!(!dev.exists(DEX_ON_PHONE));
        });
    }

    #[test]
    fn an_app_op_is_noted_once_and_put_back() {
        let dev = FakeDevice::android(34);
        with(&dev, |h, journal| {
            dev.fail_next("appops set", 0, ""); // the phone is lost before it is changed
            assert!(matches!(h.allow(WRITE_SMS), Err(Error::DeviceGone(_))));
            h.allow(WRITE_SMS).unwrap();
            h.allow(WRITE_SMS).unwrap();
            let noted = Change::AppOp {
                package: "com.android.shell".into(),
                op: WRITE_SMS.into(),
                old: "ignore".into(),
            };
            assert_eq!(open(journal, &dev), [noted]);
            assert_eq!(dev.phone_data().op(WRITE_SMS), "allow");
            h.clean_up().unwrap();
            // Not `default`: with that, adb's shell may still write.
            assert_eq!(dev.phone_data().op(WRITE_SMS), "ignore");
            assert_eq!(open(journal, &dev), []);
        });
    }

    #[test]
    fn a_phone_that_refuses_or_ignores_the_app_op_is_told_apart_from_success() {
        let dev = FakeDevice::android(34);
        with(&dev, |h, journal| {
            let refused = || {
                let e = h.allow(WRITE_SMS).unwrap_err();
                assert!(matches!(e, Error::Phone(_)), "{e:?}");
                assert_eq!(e.to_string(), NO_MESSAGES);
                h.clean_up().unwrap();
                assert_eq!(open(journal, &dev), []);
            };
            dev.answer_next("appops set", 0, "@ok\n", ""); // and nothing has changed
            refused();
            dev.refuses_app_ops();
            refused();
        });
    }

    /// Android 17 lets adb's shell see restricted messages from the start.
    #[test]
    fn an_app_op_that_is_allowed_already_is_left_alone() {
        let dev = FakeDevice::android(37);
        with(&dev, |h, journal| {
            h.allow(READ_RESTRICTED).unwrap();
            assert_eq!(open(journal, &dev), []);
            let set = |l: &String| l.starts_with("appops set");
            assert!(!dev.log().iter().any(set), "{:?}", dev.log());
        });
    }

    /// phonehop was killed: the next run takes back the file and the app op.
    #[test]
    fn a_killed_run_is_cleaned_up_by_the_next_one() {
        let dev = FakeDevice::android(34);
        with(&dev, |h, journal| {
            h.allow(WRITE_SMS).unwrap();
            add_calls(h, &[1]).unwrap();
            let undone = recover(&dev, journal).unwrap();
            assert_eq!(undone.len(), 2, "{undone:?}");
            assert!(!dev.exists(DEX_ON_PHONE));
            assert_eq!(dev.phone_data().op(WRITE_SMS), "ignore");
        });
    }

    /// Photos and attachments come and go as raw bytes after their line, line breaks and all.
    #[test]
    fn bytes_follow_their_line() {
        let dev = FakeDevice::android(34);
        let photo = b"\xff\xd8 a\nb\n{\"end\":1}\n".to_vec();
        with(&dev, |h, _| {
            let answer = h.import(CategoryId::Contacts, |send| {
                send(&json!({"account": "phone"}), &[])?;
                let line = json!({"starred": 0, "groups": [], "data": [], "bytes": photo.len()});
                send(&line, &photo)?;
                send(&json!({"starred": 1, "groups": [], "data": []}), &[])
            });
            assert_eq!(answer.unwrap().written, 2);
            let read = |files| {
                h.export(CategoryId::Contacts, files, |lines| {
                    let mut all = Vec::new();
                    while let Some(line) = lines.line()? {
                        if line.get("about").is_none() {
                            let n = line["bytes"].as_u64().unwrap_or(0);
                            all.push((line["starred"].clone(), lines.bytes(n)?));
                        }
                    }
                    Ok(all)
                })
                .unwrap()
            };
            assert_eq!(read(true), [(json!(0), photo.clone()), (json!(1), vec![])]);
            assert_eq!(read(false), [(json!(0), vec![]), (json!(1), vec![])]);
        });
    }

    /// What goes wrong on the computer is said as it is, and the phone's stream is given up. A
    /// size or a line that the helper never sends is refused before it fills the memory.
    #[test]
    fn our_own_errors_are_not_the_phones() {
        let dev = phone_with_calls(&[1, 2]);
        with(&dev, |h, _| {
            let full = || Error::Io(std::io::ErrorKind::StorageFull.into());
            let e = h.export(CategoryId::Calls, true, |lines| {
                lines.line()?;
                Err::<(), _>(full())
            });
            assert!(matches!(e, Err(Error::Io(_))), "{e:?}");
            assert_eq!(dev.abandoned().len(), 1);
            let e = h.import(CategoryId::Calls, |send| {
                send(&json!({"row": call(3)}), &[])?;
                Err(full())
            });
            assert!(matches!(e, Err(Error::Io(_))), "{e:?}");

            let e = h.export(CategoryId::Calls, true, |lines| {
                lines.line()?;
                lines.bytes(u64::MAX)
            });
            assert!(e.unwrap_err().to_string().contains("too large"));
            let mut long = call(4);
            long["number"] = "1".repeat(LONGEST_LINE as usize).into();
            dev.set_phone_data(PhoneData {
                calls: vec![long],
                ..PhoneData::default()
            });
            let e = numbers(h).unwrap_err();
            assert!(e.to_string().contains("too long"), "{e}");
        });
    }

    /// Android answers "done" to a shell without the app op, and writes nothing: the count
    /// says it.
    #[test]
    fn messages_without_the_app_op_are_not_written() {
        let dev = FakeDevice::android(34);
        with(&dev, |h, _| {
            let add = || {
                h.import(CategoryId::Messages, |send| {
                    send(&json!({"sms": {"date": 1, "body": "hi"}}), &[])?;
                    send(&json!({"mms": {}, "files": 1}), &[])?;
                    send(&json!({"part": 0, "bytes": 3}), b"png")
                })
                .unwrap()
            };
            let answer = add();
            assert_eq!((answer.written, answer.failed), (0, 1));
            assert_eq!(answer.why, ["FileNotFoundException: App op not allowed"]);
            h.allow(WRITE_SMS).unwrap();
            assert_eq!(add().written, 2);
            h.clean_up().unwrap();
            assert_eq!(add().written, 0);
            assert_eq!(dev.phone_data().mms[0].1[&0], b"png");
        });
    }

    /// `tests/emulator/helper.sh` proves this line of its library on every Android version.
    #[test]
    fn the_emulator_test_starts_the_helper_in_the_same_way() {
        let script = include_str!("../../../../../tests/emulator/personal_lib.sh");
        assert!(script.contains(&format!("START='{START}'")));
    }

    /// `wait_for_end` has to find what `START` starts.
    #[test]
    fn a_running_helper_is_found_by_how_it_was_started() {
        let line = PROCESS.trim_start_matches('^').replace(r"\.", ".");
        assert!(START.contains(&format!("exec {line}\"$@\"")), "{line}");
    }

    /// A picture message is never left without its picture.
    #[test]
    fn a_stop_comes_between_two_entries_only() {
        let (tmp, dev) = (tempfile::tempdir().unwrap(), FakeDevice::android(34));
        let journal = Journal::new(tmp.path().to_path_buf());
        let stop = StopFlag::default();
        let helper = Helper::new(&dev, &journal).stops_on(stop.clone());
        helper.allow(WRITE_SMS).unwrap();
        let answer = helper.import(CategoryId::Messages, |send| {
            send(&json!({"mms": {}, "files": 1}), &[])?;
            stop.stop();
            send(&json!({"part": 0, "bytes": 3}), b"png")?;
            send(&json!({"sms": {"date": 1, "body": "hi"}}), &[])
        });
        assert!(matches!(answer, Err(Error::Stopped)), "{answer:?}");
        let there = dev.phone_data();
        assert_eq!((there.sms.len(), there.mms.len()), (0, 1));
        assert_eq!(there.mms[0].1[&0], b"png");
    }
}
