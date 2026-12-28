//! Undoes what an earlier run left on a phone (spec §10).

use std::time::Duration;

use crate::device::cmd::Cmd;
use crate::device::root_shell::run_root;
use crate::device::settings::{get_setting, put_setting};
use crate::device::{Device, app_ops, framework, helper_process};
use crate::journal::phone_lock::PHONE_BUSY;
use crate::journal::{Change, Entry, Journal, PHONE_TEMP_ROOT};
use crate::{Error, Result};

/// Undoes one change. Ok(Some(what was done)); Ok(None) for the kinds a later restore
/// finishes instead (`restore_files`, `app_data_restore`).
pub fn undo(dev: &dyn Device, change: &Change) -> Result<Option<String>> {
    match change {
        Change::Setting {
            namespace,
            key,
            old,
        } => match put_setting(dev, namespace, key, old.as_deref()) {
            Ok(()) => Ok(Some(format!(
                "set {namespace} setting {key} back to {}",
                old.as_deref().unwrap_or("its default")
            ))),
            Err(e @ Error::DeviceGone(_)) => Err(e),
            // A phone that refuses to change settings (Xiaomi without "USB debugging (Security
            // settings)") may have refused the change too: then nothing is left to undo.
            Err(e) => match get_setting(dev, namespace, key) {
                Ok(now) if now == *old => Ok(Some(format!(
                    "the {namespace} setting {key} has its old value"
                ))),
                _ => Err(e),
            },
        },
        Change::PhoneTemp { path } => {
            let inside =
                path.starts_with(&format!("{PHONE_TEMP_ROOT}/")) || path == PHONE_TEMP_ROOT;
            if !inside || path.contains("/../") || path.ends_with("/..") {
                return Err(Error::UnsafePath(path.clone()));
            }
            let cmd = Cmd::new("rm").args(["-rf", path.as_str()]);
            dev.run(&cmd)?.check(&cmd)?;
            Ok(Some(
                "removed phonehop's temporary files from the phone".into(),
            ))
        }
        Change::InstallSession { session } => {
            let cmd = Cmd::new("pm").args(["install-abandon".to_string(), session.to_string()]);
            let out = dev.run(&cmd)?;
            // The session may be gone already (committed, or failed): fine. But a phone that
            // has just restarted may not have its package service yet, or never answer (-1).
            let unheard = |text: &str| text.contains("Can't find service");
            if out.code == -1 || unheard(&out.stderr) || unheard(&out.text()) {
                return Err(Error::Command {
                    cmd: cmd.render(),
                    code: out.code,
                    stderr: format!("{}{}", out.text(), out.stderr),
                });
            }
            Ok(Some("cancelled an unfinished app install".into()))
        }
        Change::FrameworkStopped => {
            run_root(dev, &["start"])?;
            // Not there when the phone finished the switch by itself, or never got the file.
            let unused = match run_root(dev, &["ls", "-d", framework::SSAID_NEW]) {
                Err(e @ Error::DeviceGone(_)) => return Err(e),
                found => found.is_ok(),
            };
            run_root(dev, &["rm", "-f", framework::SSAID_NEW])?;
            let mut done = "made sure that Android runs on the phone".to_string();
            if unused {
                done.push_str(", and removed a file with device IDs that was not in use yet");
            }
            Ok(Some(done))
        }
        Change::AppOp { package, op, old } => match app_ops::set(dev, package, op, old) {
            Ok(()) => Ok(Some(format!(
                "took the permission {op} back from adb's shell"
            ))),
            Err(e @ Error::DeviceGone(_)) => Err(e),
            // As with a setting: a phone that refuses this may have refused the change, too.
            Err(e) => match app_ops::get(dev, package, op) {
                Ok(now) if now == *old => {
                    Ok(Some(format!("adb's shell has no permission {op} any more")))
                }
                _ => Err(e),
            },
        },
        Change::RestoreFiles { .. } | Change::AppDataRestore { .. } => Ok(None),
    }
}

fn still_open(change: &Change) -> String {
    match change {
        Change::RestoreFiles { .. } => {
            "an earlier restore or move to this phone was cut short; running the same one again finishes it"
                .into()
        }
        Change::AppDataRestore { package } => format!(
            "the app data of {package} was being replaced when phonehop stopped; restore or move it again, or clear the app's data"
        ),
        other => format!("an earlier change is still open ({})", other.kind()),
    }
}

/// The step that made change `id` is finished: undo it now and forget it.
pub fn undo_now(dev: &dyn Device, journal: &Journal, id: u64) -> Result<()> {
    if let Some(e) = journal.get(id)? {
        undo(dev, &e.change)?;
        journal.clear(id)?;
    }
    Ok(())
}

/// First part of `recover`: starts an Android that an earlier run stopped, and waits for it.
/// Nothing else works before, so also no wait for a phone that is ready. Its entry stays for
/// `undo_pending`, because a locked phone may refuse root. Returns what to tell the user.
pub fn start_stopped_android(dev: &dyn Device, journal: &Journal) -> Result<Option<String>> {
    let pending = journal.pending(&dev.info().serial)?;
    if !pending
        .iter()
        .any(|e| matches!(e.change, Change::FrameworkStopped))
    {
        return Ok(None);
    }
    if let Err(e @ Error::DeviceGone(_)) = run_root(dev, &["start"]) {
        return Err(e);
    }
    match framework::wait_for_framework(dev, framework::FRAMEWORK_TIMEOUT) {
        Ok(()) => Ok(None),
        Err(e @ Error::DeviceGone(_)) => Err(e),
        Err(e) => Ok(Some(e.to_string())),
    }
}

/// Second part of `recover`. Can be run again after a lost phone: `undone` keeps one notice
/// for each entry that is undone and forgotten. Returns the notices about the others: an undo
/// that fails keeps its entry, and entries this version cannot read are left alone.
/// A helper that still writes gets up to `limit` first, and `waiting` is told: without its
/// permission it would leave a message half written.
pub fn undo_pending(
    dev: &dyn Device,
    journal: &Journal,
    limit: Duration,
    undone: &mut Vec<String>,
    waiting: &mut dyn FnMut(String),
) -> Result<Vec<String>> {
    let serial = &dev.info().serial;
    let mut entries: Vec<Entry> = journal.pending(serial)?;
    entries.sort_by_key(|e| !matches!(e.change, Change::FrameworkStopped));
    let of_helper = |c: &Change| matches!(c, Change::AppOp { .. } | Change::PhoneTemp { .. });
    if entries.iter().any(|e| of_helper(&e.change)) {
        // Who calls this names the phone, as in its notices.
        undone.extend(helper_process::wait_for_end(dev, "phone", limit, waiting)?);
    }
    let mut open = Vec::new();
    for e in &entries {
        match undo(dev, &e.change) {
            Ok(Some(done)) => {
                journal.clear(e.id)?;
                undone.push(format!("An earlier run was interrupted: {done}."));
            }
            Ok(None) => open.push(still_open(&e.change)),
            Err(e @ Error::DeviceGone(_)) => return Err(e),
            Err(err) => open.push(format!(
                "could not undo an earlier change ({}): {err}",
                e.change.kind()
            )),
        }
    }
    open.extend(journal.unknown_notices(serial)?);
    Ok(open)
}

/// Undoes what an earlier run left on this phone, before anything else (spec §10). A job
/// runs the two parts itself, and waits in between until the phone is ready.
pub fn recover(dev: &dyn Device, journal: &Journal) -> Result<Vec<String>> {
    recover_and_tell(dev, journal, &mut |_| {})
}

fn recover_and_tell(
    dev: &dyn Device,
    journal: &Journal,
    waiting: &mut dyn FnMut(String),
) -> Result<Vec<String>> {
    let mut notices: Vec<String> = start_stopped_android(dev, journal)?.into_iter().collect();
    let limit = helper_process::LIMIT;
    let open = undo_pending(dev, journal, limit, &mut notices, waiting)?;
    notices.extend(open);
    Ok(notices)
}

/// `recover` for a command that takes no part in the one-job-per-phone rule (`check`):
/// while a job runs on this phone, its open changes are its own and stay. A damaged journal
/// is a notice here: `check` changes nothing on the phone, so it can still run. `waiting` is
/// told when the phone still writes for an earlier run.
pub fn recover_unless_busy(
    dev: &dyn Device,
    journal: &Journal,
    waiting: &mut dyn FnMut(String),
) -> Result<Vec<String>> {
    let serial = &dev.info().serial;
    if !journal.file().exists() && !journal.phone_lock_path(serial).exists() {
        return Ok(Vec::new()); // nothing to undo, no job ever ran: create nothing
    }
    let Some(_lock) = journal.lock_phone(serial)? else {
        return Ok(vec![format!(
            "{PHONE_BUSY}; unfinished changes of earlier runs were not looked at"
        )]);
    };
    match recover_and_tell(dev, journal, waiting) {
        Err(e @ Error::JournalDamaged(_)) => Ok(vec![e.to_string()]),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
    use crate::journal::tests::{KEY, raw, unknown_entries, write_raw};
    use crate::model::phone::RootMode;

    fn setting_change(old: Option<&str>) -> Change {
        Change::Setting {
            namespace: "global".into(),
            key: KEY.into(),
            old: old.map(str::to_string),
        }
    }

    #[test]
    fn recover_undoes_settings_temp_files_and_a_stopped_framework() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        dev.put_file(&format!("{PHONE_TEMP_ROOT}/job1/a.apk"), b"x", 1);
        j.record(&s, setting_change(Some("1"))).unwrap();
        j.record(
            &s,
            Change::PhoneTemp {
                path: format!("{PHONE_TEMP_ROOT}/job1"),
            },
        )
        .unwrap();
        dev.run(&Cmd::new("stop").root()).unwrap();
        assert!(!dev.framework_running());
        j.record(&s, Change::FrameworkStopped).unwrap();
        j.record("OTHER", Change::FrameworkStopped).unwrap();

        let notices = recover(&dev, &j).unwrap();
        assert_eq!(notices.len(), 3, "{notices:?}");
        // It may have run all the time.
        assert!(notices[0].contains("Android runs"), "{notices:?}");
        assert!(!notices[0].contains("device IDs"), "{notices:?}");
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("1"));
        assert!(!dev.exists(&format!("{PHONE_TEMP_ROOT}/job1/a.apk")));
        assert!(dev.framework_running());
        assert!(j.pending(&s).unwrap().is_empty());
        assert_eq!(
            j.pending("OTHER").unwrap().len(),
            1,
            "other phones keep theirs"
        );
    }

    /// A phone that finished the switch by itself has used the file.
    #[test]
    fn a_file_with_device_ids_is_mentioned_only_when_one_was_removed() {
        for left_there in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let j = Journal::new(tmp.path());
            let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
            if left_there {
                dev.put_file(framework::SSAID_NEW, b"x", 1);
            }
            j.record(&dev.info().serial, Change::FrameworkStopped)
                .unwrap();
            let notices = recover(&dev, &j).unwrap();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].contains("device IDs"), left_there, "{notices:?}");
            assert!(!dev.exists(framework::SSAID_NEW));
        }
    }

    /// Whether the file is there is not known then, so nothing is forgotten.
    #[test]
    fn a_phone_lost_while_it_looks_for_the_file_keeps_the_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let serial = dev.info().serial.clone();
        dev.put_file(framework::SSAID_NEW, b"x", 1);
        j.record(&serial, Change::FrameworkStopped).unwrap();
        dev.disconnect_on(&format!("ls -d {}", framework::SSAID_NEW), 1);
        let result = recover(&dev, &j);
        assert!(matches!(result, Err(Error::DeviceGone(_))), "{result:?}");
        assert_eq!(j.pending(&serial).unwrap().len(), 1);
        let notices = recover(&dev, &j).unwrap();
        assert!(notices[0].contains("device IDs"), "{notices:?}");
        assert!(j.pending(&serial).unwrap().is_empty());
        assert!(!dev.exists(framework::SSAID_NEW));
    }

    /// Settings come back a moment after the framework (see `framework::wait_for_framework`):
    /// the setting is put back only once they answer, not lost with a "could not undo".
    #[test]
    fn recover_waits_for_settings_after_starting_the_framework() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        j.record(&s, setting_change(Some("1"))).unwrap();
        dev.run(&Cmd::new("stop").root()).unwrap();
        j.record(&s, Change::FrameworkStopped).unwrap();
        dev.settings_late_after_start(3);

        let notices = recover(&dev, &j).unwrap();
        assert_eq!(
            dev.setting("global", KEY).as_deref(),
            Some("1"),
            "{notices:?}"
        );
        assert!(j.pending(&s).unwrap().is_empty(), "{notices:?}");
        assert!(
            notices.iter().all(|n| !n.contains("could not")),
            "{notices:?}"
        );
    }

    /// A Xiaomi phone without "USB debugging (Security settings)" refuses every change of a
    /// setting, also the one back. A setting that has its old value needs none.
    #[test]
    fn a_setting_the_phone_will_not_change_is_forgotten_once_it_has_its_old_value() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        dev.refuses_usb_security_settings();
        dev.set_setting("global", KEY, "1");
        j.record(&s, setting_change(Some("1"))).unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert!(j.pending(&s).unwrap().is_empty(), "{notices:?}");
        assert!(
            notices.iter().all(|n| !n.contains("could not undo")),
            "{notices:?}"
        );
        assert!(recover(&dev, &j).unwrap().is_empty(), "said once");

        // Still changed: the entry stays, and the next run tries again.
        dev.set_setting("global", KEY, "0");
        j.record(&s, setting_change(Some("1"))).unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert_eq!(j.pending(&s).unwrap().len(), 1);
        assert!(notices[0].contains("could not undo"), "{notices:?}");
    }

    fn write_sms(old: &str) -> Change {
        Change::AppOp {
            package: app_ops::SHELL.into(),
            op: "WRITE_SMS".into(),
            old: old.into(),
        }
    }

    #[test]
    fn an_app_op_goes_back_to_its_old_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let (j, dev) = (Journal::new(tmp.path()), FakeDevice::android(34));
        let serial = dev.info().serial.clone();
        let now = || app_ops::get(&dev, app_ops::SHELL, "WRITE_SMS").unwrap();
        j.record(&serial, write_sms("ignore")).unwrap();
        app_ops::set(&dev, app_ops::SHELL, "WRITE_SMS", "allow").unwrap();

        dev.cut_next_answer_to("appops set", 0, 0); // the phone is lost, and old adb says nothing
        let lost = recover(&dev, &j);
        assert!(matches!(lost, Err(Error::DeviceGone(_))), "{lost:?}");
        assert_eq!(j.pending(&serial).unwrap().len(), 1);

        let notices = recover(&dev, &j).unwrap();
        assert!(notices[0].contains("permission WRITE_SMS"), "{notices:?}");
        assert_eq!(now(), "ignore");
        assert!(j.pending(&serial).unwrap().is_empty());

        // A phone that refuses the change refused the first one, too: nothing is left to undo.
        dev.refuses_app_ops();
        j.record(&serial, write_sms("ignore")).unwrap();
        assert_eq!(recover(&dev, &j).unwrap().len(), 1);
        assert!(j.pending(&serial).unwrap().is_empty());
    }

    /// Without its permission or its file, a helper that still writes could leave half a message.
    #[test]
    fn nothing_is_taken_from_a_helper_that_still_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let (j, dev) = (Journal::new(tmp.path()), FakeDevice::android(34));
        let serial = dev.info().serial.clone();
        let path = format!("{PHONE_TEMP_ROOT}/helper.dex");
        j.record(&serial, Change::PhoneTemp { path }).unwrap();
        j.record(&serial, write_sms("ignore")).unwrap();
        dev.old_helper_runs_for(2);
        assert_eq!(recover(&dev, &j).unwrap().len(), 2);
        let log = dev.log();
        let last_look = log.iter().rposition(|c| c.contains("pgrep")).unwrap();
        for undo in ["appops set", "rm -rf"] {
            let at = log.iter().position(|c| c.contains(undo)).unwrap();
            assert!(at > last_look, "{undo}: {log:?}");
        }
        assert_eq!(log.iter().filter(|c| c.contains("pgrep")).count(), 3);
    }

    /// The user switched "USB debugging (Security settings)" off meanwhile: the permission is
    /// still there, so the entry stays, and the next run tries again.
    #[test]
    fn an_app_op_that_cannot_be_put_back_stays_in_the_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let (j, dev) = (Journal::new(tmp.path()), FakeDevice::android(34));
        let serial = dev.info().serial.clone();
        app_ops::set(&dev, app_ops::SHELL, "WRITE_SMS", "allow").unwrap();
        dev.refuses_app_ops();
        j.record(&serial, write_sms("ignore")).unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert!(
            notices[0].contains("could not undo an earlier change (app_op)"),
            "{notices:?}"
        );
        assert_eq!(j.pending(&serial).unwrap().len(), 1);
    }

    #[test]
    fn an_unset_setting_is_deleted_again() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        dev.set_setting("global", KEY, "0");
        let id = j.record(&dev.info().serial, setting_change(None)).unwrap();
        undo_now(&dev, &j, id).unwrap();
        assert_eq!(dev.setting("global", KEY), None);
        assert!(j.get(id).unwrap().is_none());
    }

    #[test]
    fn entries_a_later_run_finishes_stay_and_are_explained() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        j.record(
            &s,
            Change::RestoreFiles {
                backup: "b".into(),
                log: "restore-1.log".into(),
            },
        )
        .unwrap();
        j.record(
            &s,
            Change::AppDataRestore {
                package: "com.example.chat".into(),
            },
        )
        .unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert!(notices[0].contains("cut short"), "{notices:?}");
        assert_eq!(
            notices[1],
            "the app data of com.example.chat was being replaced when phonehop stopped; restore or move it again, or clear the app's data"
        );
        assert_eq!(j.pending(&s).unwrap().len(), 2);
    }

    #[test]
    fn recover_skips_unknown_entries_with_a_notice_and_undoes_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        dev.put_file(&format!("{PHONE_TEMP_ROOT}/job1/a.apk"), b"x", 1);
        j.record(&s, setting_change(Some("1"))).unwrap();
        let mut entries = raw(tmp.path());
        let unknown = unknown_entries(&s);
        entries.extend(unknown.clone());
        let other = serde_json::json!({"id": 9, "serial": "OTHER", "kind": "sms_role"});
        entries.push(other.clone());
        write_raw(tmp.path(), &entries);
        j.record(
            &s,
            Change::PhoneTemp {
                path: format!("{PHONE_TEMP_ROOT}/job1"),
            },
        )
        .unwrap();

        let notices = recover(&dev, &j).unwrap();
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("1"));
        assert!(!dev.exists(&format!("{PHONE_TEMP_ROOT}/job1/a.apk")));
        let path = tmp.path().join("journal.json");
        let left: Vec<&String> = notices
            .iter()
            .filter(|n| n.contains("was left as it is"))
            .collect();
        let expected: Vec<String> = ["sms_role", "phone_temp", "setting", "unknown", "unknown"]
            .iter()
            .map(|kind| {
                format!(
                    "an entry from a newer phonehop ({kind}) in {} was left as it is; run that version to undo it",
                    path.display()
                )
            })
            .collect();
        assert_eq!(left, expected.iter().collect::<Vec<_>>());
        assert_eq!(notices.len(), 7, "{notices:?}");
        let mut kept = unknown;
        kept.push(other);
        assert_eq!(raw(tmp.path()), kept);
    }

    #[test]
    fn a_temp_path_outside_phonehops_folder_is_never_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        dev.put_file("/storage/emulated/0/DCIM/a.jpg", b"a", 1);
        j.record(
            &dev.info().serial,
            Change::PhoneTemp {
                path: "/storage/emulated/0/DCIM".into(),
            },
        )
        .unwrap();
        let notices = recover(&dev, &j).unwrap();
        assert!(notices[0].starts_with("could not undo"), "{notices:?}");
        assert!(dev.exists("/storage/emulated/0/DCIM/a.jpg"));
        assert_eq!(j.pending(&dev.info().serial).unwrap().len(), 1);
    }

    /// The running job's changes look like leftovers to anyone else.
    #[test]
    fn check_leaves_a_running_jobs_changes_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path());
        let dev = FakeDevice::android(34);
        let s = dev.info().serial.clone();
        dev.set_setting("global", KEY, "0");
        let held = j.lock_phone(&s).unwrap();
        j.record(&s, setting_change(Some("1"))).unwrap();
        let notices = recover_unless_busy(&dev, &j, &mut |_| {}).unwrap();
        assert!(
            notices.len() == 1 && notices[0].contains("another phonehop is working"),
            "{notices:?}"
        );
        assert_eq!(j.pending(&s).unwrap().len(), 1);
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("0"));
        drop(held);
        recover_unless_busy(&dev, &j, &mut |_| {}).unwrap();
        assert!(j.pending(&s).unwrap().is_empty());
        assert_eq!(dev.setting("global", KEY).as_deref(), Some("1"));
    }

    #[test]
    fn a_check_with_nothing_to_undo_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let j = Journal::new(tmp.path().join("state"));
        let dev = FakeDevice::android(34);
        assert!(
            recover_unless_busy(&dev, &j, &mut |_| {})
                .unwrap()
                .is_empty()
        );
        assert!(!tmp.path().join("state").exists());
    }
}
