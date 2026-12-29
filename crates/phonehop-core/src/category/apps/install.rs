//! Installs an app from the backup in one install session.

use std::sync::mpsc;
use std::time::Duration;

use crate::counting_reader::CountingReader;
use crate::device::cmd::Cmd;
use crate::device::packages::OWNER;
use crate::device::{CmdOutput, Device};
use crate::error::one_line;
use crate::format::AppRecord;
use crate::format::part_reader::SeriesReader;
use crate::journal::{Change, Journal, undo_now};
use crate::model::event::StepProgress;
use crate::model::package_name::valid_package;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallDecision {
    Install,
    SameInstalled,
    NewerInstalled(u64),
    NeedsNewerAndroid,
}

/// Skip same or newer installed versions; never downgrade.
pub fn decide(rec: &AppRecord, installed: Option<u64>, target_sdk: u32) -> InstallDecision {
    if rec.min_sdk > target_sdk {
        return InstallDecision::NeedsNewerAndroid;
    }
    match installed {
        Some(v) if v == rec.version_code => InstallDecision::SameInstalled,
        Some(v) if v > rec.version_code => InstallDecision::NewerInstalled(v),
        _ => InstallDecision::Install,
    }
}

/// Plain words for `pm`'s answer. The phone prints `Failure [CODE: …]` on stdout (API 37),
/// so callers pass stdout and stderr together.
pub fn install_failure_message(text: &str) -> String {
    let code = text
        .split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
        .find(|w| w.starts_with("INSTALL_FAILED_") || w.starts_with("INSTALL_PARSE_FAILED_"))
        .unwrap_or("");
    let plain = match code {
        "INSTALL_FAILED_UPDATE_INCOMPATIBLE" => {
            "the phone has this app signed by someone else; uninstall it there first"
        }
        "INSTALL_FAILED_VERSION_DOWNGRADE" => "the phone has a newer version of this app",
        "INSTALL_FAILED_OLDER_SDK" => "the app needs a newer Android version",
        "INSTALL_FAILED_NO_MATCHING_ABIS" => "the app is made for another processor type",
        "INSTALL_FAILED_INSUFFICIENT_STORAGE" => "the phone is full",
        "INSTALL_FAILED_DEPRECATED_SDK_VERSION" => "the app is too old for this Android version",
        "INSTALL_FAILED_USER_RESTRICTED" => {
            "this phone blocks installs over USB (Xiaomi: turn on 'Install via USB'; Samsung: turn off Auto Blocker)"
        }
        "INSTALL_FAILED_VERIFICATION_FAILURE" | "INSTALL_FAILED_ABORTED" => {
            "Play Protect or someone on the phone stopped the install"
        }
        _ => "",
    };
    let detail = one_line(text.lines().find(|l| l.contains("Failure")).unwrap_or(text));
    if plain.is_empty() {
        format!("install failed: {detail}")
    } else {
        format!("{plain} ({code})")
    }
}

fn parse_session(text: &str) -> Option<u32> {
    let s = text.split_once('[')?.1;
    s.split_once(']')?.0.trim().parse().ok()
}

/// `dev.run`, calling `on_slow` once if there is no answer after `slow_after`. It waits on.
fn run_noticing(
    dev: &dyn Device,
    cmd: &Cmd,
    slow_after: Duration,
    on_slow: impl FnOnce(),
) -> Result<CmdOutput> {
    std::thread::scope(|s| {
        let (tx, rx) = mpsc::channel::<()>();
        let run = s.spawn(move || {
            let _tx = tx; // dropped with the answer, which ends the wait below
            dev.run(cmd)
        });
        if rx.recv_timeout(slow_after) == Err(mpsc::RecvTimeoutError::Timeout) {
            on_slow();
        }
        run.join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn write_and_commit(
    dev: &dyn Device,
    session: u32,
    series: SeriesReader,
    rec: &AppRecord,
    notice_after: Duration,
    step: &mut dyn FnMut(StepProgress),
) -> Result<()> {
    let mut written = 0usize;
    for part in series.parts() {
        let mut ar = series.open(part)?;
        for entry in ar.entries()? {
            let mut e = entry?;
            let name = e.path()?.to_string_lossy().to_string();
            if name.contains('/') || !name.ends_with(".apk") || !rec.apks.contains(&name) {
                return Err(Error::UnsafePath(format!("{}: {name}", rec.package)));
            }
            let size = e.size();
            // The phone confirms the whole APK: adb before 35.0.1 ends with 0 when it loses
            // the phone, and a cut APK would then be committed.
            let cmd = Cmd::new("pm")
                .args(["install-write", "-S"])
                .arg(size.to_string())
                .arg(session.to_string())
                .arg(name.as_str())
                .arg("-")
                .confirmed();
            let mut sink = dev.write_stream(&cmd)?;
            let copied = std::io::copy(
                &mut CountingReader {
                    inner: &mut e,
                    progress: &mut |n| step(StepProgress::Bytes(n)),
                },
                &mut *sink,
            );
            let out = sink.finish()?;
            let copied = copied.map(|_| ()).map_err(Error::from);
            // pm's own words (like a full phone), not our broken pipe.
            let pm_stopped = copied.as_ref().err().is_none_or(Error::is_broken_pipe);
            if out.code != 0 && pm_stopped {
                return Err(Error::Phone(install_failure_message(&format!(
                    "{}{}",
                    out.text(),
                    out.stderr
                ))));
            }
            copied?;
            if !out.is_confirmed() {
                return Err(Error::DeviceGone(dev.info().serial.clone()));
            }
            written += 1;
        }
    }
    if written != rec.apks.len() {
        return Err(Error::Format(format!(
            "{}: {} has {written} of {} APK files",
            rec.package,
            series.source().the(),
            rec.apks.len()
        )));
    }
    let commit = Cmd::new("pm").args(["install-commit".to_string(), session.to_string()]);
    let phone = series.source().phone();
    let out = run_noticing(dev, &commit, notice_after, || {
        step(StepProgress::Waiting(format!(
            "Waiting for {phone}: {} is not installed yet; if {phone} asks about it (Play Protect), answer there",
            rec.package
        )));
    })?;
    let text = format!("{}{}", out.text(), out.stderr);
    if out.code == 0 && text.contains("Success") {
        Ok(())
    } else {
        Err(Error::Phone(install_failure_message(&text)))
    }
}

/// How long `pm install-commit` may take before the user is told to look at the phone:
/// Play Protect can wait there for a tap for minutes.
pub const INSTALL_NOTICE_AFTER: Duration = Duration::from_secs(10);

/// Abandons the sessions an attempt cut off by a lost phone left open, and forgets them.
/// Only this job installs apps on this phone (`Journal::lock_phone_for_job`).
fn close_earlier_sessions(dev: &dyn Device, journal: &Journal) -> Result<()> {
    for e in journal.pending(&dev.info().serial)? {
        if matches!(e.change, Change::InstallSession { .. }) {
            // On another error the entry stays for the next run; this install does not
            // depend on it.
            if let Err(gone @ Error::DeviceGone(_)) = undo_now(dev, journal, e.id) {
                return Err(gone);
            }
        }
    }
    Ok(())
}

/// Installs one app from its APK series in one session. The session
/// is journaled; on any failure it is abandoned, after a lost phone the retry or the next
/// run does it.
pub fn install(
    dev: &dyn Device,
    journal: &Journal,
    series: SeriesReader,
    rec: &AppRecord,
    with_installer: bool,
    notice_after: Duration,
    step: &mut dyn FnMut(StepProgress),
) -> Result<()> {
    close_earlier_sessions(dev, journal)?;
    series.verify()?;
    // Without a user, Android installs the app for every user of the phone.
    let mut create = Cmd::new("pm")
        .args(["install-create", "--user", OWNER, "-r", "-S"])
        .arg(rec.apk_bytes.to_string());
    if with_installer {
        // A backup is untrusted: a name that is no app never reaches the phone.
        if let Some(i) = rec.installer.as_ref().filter(|i| valid_package(i)) {
            create = create.args(["-i", i.as_str()]);
        }
    }
    if dev.info().sdk >= 34 {
        create = create.arg("--bypass-low-target-sdk-block");
    }
    let out = dev.run(&create)?;
    let session = parse_session(&out.text()).ok_or_else(|| Error::Command {
        cmd: create.render(),
        code: out.code,
        stderr: format!("{}{}", out.text(), out.stderr),
    })?;
    let id = journal.record(&dev.info().serial, Change::InstallSession { session })?;
    let result = write_and_commit(dev, session, series, rec, notice_after, step);
    if matches!(result, Err(Error::DeviceGone(_))) {
        return result; // the journal entry stays: the retry or the next run abandons it
    }
    if result.is_err() {
        // A failed commit already removed the session (the phone then answers 255): fine.
        // If the phone does not hear it, the entry stays for the next run.
        let _ = undo_now(dev, journal, id);
    } else {
        journal.clear(id)?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::apps::tests::backed_up;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::test_support::{fixture, store};

    #[test]
    fn installs_with_the_original_installer_and_clears_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(35).with_serial("NEW");
        target.install_app(store());
        let journal = Journal::new(tmp.path().join(".state"));
        let mut sent = 0;
        install(
            &target,
            &journal,
            SeriesReader::new(tmp.path(), &parts, None),
            &rec,
            true,
            INSTALL_NOTICE_AFTER,
            &mut |s| {
                if let StepProgress::Bytes(n) = s {
                    sent += n;
                }
            },
        )
        .unwrap();
        let got = target.app("com.example.chat").unwrap();
        assert_eq!(got.version_code, 7);
        assert_eq!(got.installer.as_deref(), Some("com.android.vending"));
        assert_eq!(got.splits, vec!["config.de".to_string()]);
        assert_eq!(sent, rec.apk_bytes);
        assert!(journal.pending("NEW").unwrap().is_empty());
        assert!(
            target
                .log()
                .iter()
                .any(|c| c.contains("--bypass-low-target-sdk-block"))
        );
        let old = FakeDevice::android(33).with_serial("OLD");
        install(
            &old,
            &journal,
            SeriesReader::new(tmp.path(), &parts, None),
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(old.app("com.example.chat").unwrap().installer, None);
        assert!(!old.log().iter().any(|c| c.contains("bypass")));
    }

    /// The phone prints the refusal on stdout (tried 2026-12-21); the words come from it.
    #[test]
    fn a_refused_install_is_abandoned_and_explained() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.install_app(FakeApp::new("com.example.chat", 5).signed_by("someone-else"));
        let journal = Journal::new(tmp.path().join(".state"));
        let err = install(
            &target,
            &journal,
            SeriesReader::new(tmp.path(), &parts, None),
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, Error::Phone(_)), "{err:?}");
        let err = err.to_string();
        assert!(err.contains("signed by someone else"), "{err}");
        assert!(err.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"), "{err}");
        assert_eq!(target.open_sessions(), 0);
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_phone_that_stops_reading_an_apk_is_quoted() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.stop_next_install_write("Failure [INSTALL_FAILED_INSUFFICIENT_STORAGE]");
        let journal = Journal::new(tmp.path().join(".state"));
        let err = install(
            &target,
            &journal,
            SeriesReader::new(tmp.path(), &parts, None),
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("the phone is full"), "{err}");
    }

    #[test]
    fn a_lost_phone_leaves_the_session_for_the_next_run() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.disconnect_next_stream(1);
        let journal = Journal::new(tmp.path().join(".state"));
        let r = install(
            &target,
            &journal,
            SeriesReader::new(tmp.path(), &parts, None),
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        );
        assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
        crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(target.open_sessions(), 0);
    }

    #[test]
    fn a_session_the_phone_could_not_abandon_stays_in_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        let journal = Journal::new(tmp.path().join(".state"));
        let run = || {
            install(
                &target,
                &journal,
                SeriesReader::new(tmp.path(), &parts, None),
                &rec,
                false,
                INSTALL_NOTICE_AFTER,
                &mut |_| {},
            )
        };
        target.disconnect_next_stream(1);
        assert!(matches!(run(), Err(Error::DeviceGone(_))));
        // Right after a restart the package service is not up yet.
        target.fail_next_run(20, "cmd: Can't find service: package");
        run().unwrap();
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
        assert_eq!(target.open_sessions(), 1);
        crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(target.open_sessions(), 0);
        assert!(journal.pending(&target.info().serial).unwrap().is_empty());
    }

    #[test]
    fn a_phone_lost_while_a_failed_install_is_abandoned_keeps_the_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        let target = FakeDevice::android(34);
        target.stop_next_install_write("Failure [INSTALL_FAILED_INSUFFICIENT_STORAGE]");
        target.disconnect_on("pm install-abandon 101", 1);
        let journal = Journal::new(tmp.path().join(".state"));
        let err = install(
            &target,
            &journal,
            SeriesReader::new(tmp.path(), &parts, None),
            &rec,
            false,
            INSTALL_NOTICE_AFTER,
            &mut |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("the phone is full"), "{err}");
        assert_eq!(journal.pending(&target.info().serial).unwrap().len(), 1);
        crate::journal::recover(&target, &journal).unwrap();
        assert_eq!(target.open_sessions(), 0);
    }

    #[test]
    fn decides_what_to_do_with_an_app() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, _) = backed_up(tmp.path());
        assert_eq!(decide(&rec, None, 34), InstallDecision::Install);
        assert_eq!(decide(&rec, Some(6), 34), InstallDecision::Install);
        assert_eq!(decide(&rec, Some(7), 34), InstallDecision::SameInstalled);
        assert_eq!(
            decide(&rec, Some(9), 34),
            InstallDecision::NewerInstalled(9)
        );
        assert_eq!(decide(&rec, None, 27), InstallDecision::NeedsNewerAndroid);
    }

    #[test]
    fn failure_codes_become_plain_words() {
        let m = install_failure_message(
            "Failure [INSTALL_FAILED_USER_RESTRICTED: Install canceled by user]\n",
        );
        assert!(
            m.contains("Install via USB") && m.contains("INSTALL_FAILED_USER_RESTRICTED"),
            "{m}"
        );
        let m = install_failure_message("Failure [INSTALL_FAILED_SOMETHING_NEW: x]");
        assert_eq!(
            m,
            "install failed: Failure [INSTALL_FAILED_SOMETHING_NEW: x]"
        );
        let m = install_failure_message("Error: no such session\r\n    at com.android.Pm\n");
        assert_eq!(
            m,
            "install failed: Error: no such session at com.android.Pm"
        );
        let fixture = fixture("install-commit-fail.stdout");
        let m = install_failure_message(&fixture);
        assert!(
            m.starts_with("the phone has this app signed by someone else"),
            "{m}"
        );
    }
}
