//! Restores the device ID of each app (spec §8.6): root, confirmed. It restarts the Android
//! framework.

use std::collections::BTreeSet;

use crate::category::device_id;
use crate::device::framework::{Connection, LOST_PHONE};
use crate::engine::job_run::JobRun;
use crate::engine::restore::parts::Parts;
use crate::engine::{RestoreJob, RestorePlan};
use crate::model::category::CategoryId;
use crate::model::source::Source;

pub(crate) fn restore_device_ids(
    run: &mut JobRun,
    src: &dyn Parts,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
    failed_installs: &BTreeSet<String>,
) {
    if plan.deviceid.is_empty() || run.stopped_before("deviceid", CategoryId::DeviceId) {
        return;
    }
    let dev = run.dev;
    if !job.confirm_device_id {
        run.skipped(
            "deviceid",
            CategoryId::DeviceId,
            "needs confirmation (--yes)".into(),
        );
        return;
    }
    run.started("deviceid", 0);
    let mut left_out = Vec::new();
    let mut underway = device_id::Underway::default();
    let lost = format!(
        "The connection to phone {} was lost while its screen was restarting. {LOST_PHONE} Waiting up to {} seconds.",
        dev.info().serial,
        job.reconnect_timeout.as_secs()
    );
    let read = run.retry("deviceid", || {
        let got = src.get(&plan.deviceid, &mut |_| {})?;
        let read = device_id::read_backup(src.reader(&got));
        src.done_with(&got);
        read
    });
    let result = read.and_then(|mut ids| {
        // --apps: only the picked apps get their ID, as in a backup.
        if let Some(picked) = &job.apps {
            ids.retain(|i| picked.contains(&i.package));
        }
        // As for permissions: the app on the phone may be someone else's.
        ids.retain(|i| {
            let keep = !failed_installs.contains(&i.package);
            if !keep {
                left_out.push(format!(
                    "{}: {} version of the app could not be installed",
                    i.package,
                    src.source().its()
                ));
            }
            keep
        });
        let (journal, settle) = (&job.journal, job.framework_settle);
        let written = run.retry("deviceid", || {
            device_id::write_new_file(dev, journal, &ids, settle, &mut underway)
        });
        match written {
            Ok(s) if s.restored > 0 => device_id::put_in_place(
                dev,
                journal,
                &mut underway,
                job.framework_timeout,
                job.reconnect_timeout,
                &mut |connection| match connection {
                    Connection::Lost => run.waiting(lost.clone()),
                    Connection::Back => run.notice("The phone is back; phonehop goes on.".into()),
                },
                src.source(),
            )
            .map(|warning| (s, warning)),
            Ok(s) => Ok((s, None)),
            Err(e) => {
                device_id::clean_up(dev, journal, &mut underway);
                Err(e)
            }
        }
    });
    match result {
        Ok((s, warning)) => {
            let detail = if s.restored > 0 {
                format!(
                    "{} app device IDs (the phone's screen restarted)",
                    s.restored
                )
            } else {
                "no installed app to give an ID to".to_string()
            };
            let mut warnings: Vec<String> = s
                .not_installed
                .iter()
                .map(|p| format!("{p}: the app is not installed"))
                .collect();
            warnings.append(&mut left_out);
            warnings.extend(warning);
            if s.invalid > 0 {
                let of = match src.source() {
                    Source::Backup => "in the backup",
                    Source::OldPhone => "of the old phone",
                };
                warnings.push(format!(
                    "{} device IDs {of} are not valid and were left out",
                    s.invalid
                ));
            }
            run.done("deviceid", CategoryId::DeviceId, detail, warnings);
        }
        Err(e) => {
            let warnings = if underway.android_may_be_stopped {
                vec!["Android may still be stopped on the phone, so its screen can stay black: connect the phone and run phonehop check, or restart the phone".into()]
            } else {
                Vec::new()
            };
            run.fail_with("deviceid", CategoryId::DeviceId, &e, warnings);
        }
    }
}
