//! Restores the device ID of each app (spec §8.6): root, confirmed. It restarts the Android
//! framework.

use std::collections::BTreeSet;

use crate::category::device_id;
use crate::engine::job_run::Ctx;
use crate::engine::{RestoreJob, RestorePlan};
use crate::format::BackupDir;
use crate::journal::Change;
use crate::model::category::CategoryId;
use crate::model::event::Event;

pub(crate) fn restore_device_ids(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
    not_updated: &BTreeSet<String>,
) {
    if plan.deviceid.is_empty() || ctx.stopped_before("deviceid", CategoryId::DeviceId) {
        return;
    }
    let dev = ctx.dev;
    if !job.confirm_device_id {
        ctx.skipped(
            "deviceid",
            CategoryId::DeviceId,
            "needs confirmation (--yes)".into(),
        );
        return;
    }
    ctx.started("deviceid", 0);
    let mut left_out = Vec::new();
    let sink = &mut *ctx.sink;
    let result = device_id::read_backup(dir.series(&plan.deviceid)).and_then(
        |mut ids| {
            // --apps: only the picked apps get their ID, as in a backup.
            if let Some(picked) = &job.apps {
                ids.retain(|i| picked.contains(&i.package));
            }
            // As for permissions: the app on the phone may be someone else's.
            ids.retain(|i| {
                let keep = !not_updated.contains(&i.package);
                if !keep {
                    left_out.push(format!(
                        "{}: the backup's version of the app could not be installed",
                        i.package
                    ));
                }
                keep
            });
            device_id::restore(
                dev,
                &job.journal,
                &ids,
                job.framework_settle,
                job.framework_timeout,
                job.reconnect_timeout,
                &mut || {
                    sink.emit(&Event::Waiting {
                        reason: format!(
                            "Phone {} disconnected while its screen was restarting. Plug it back in; waiting up to {} seconds.",
                            dev.info().serial,
                            job.reconnect_timeout.as_secs()
                        ),
                    })
                },
            )
        },
    );
    match result {
        Ok(s) => {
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
            if s.invalid > 0 {
                warnings.push(format!(
                    "{} device IDs in the backup are not valid and were left out",
                    s.invalid
                ));
            }
            ctx.done("deviceid", CategoryId::DeviceId, detail, warnings);
        }
        Err(e) => {
            let stopped = job
                .journal
                .pending(&dev.info().serial)
                .unwrap_or_default()
                .iter()
                .any(|e| matches!(e.change, Change::FrameworkStopped));
            let warnings = if stopped {
                vec!["Android may still be stopped on the phone, so its screen can stay black: connect the phone and run phonehop check, or restart the phone".into()]
            } else {
                Vec::new()
            };
            ctx.fail_with("deviceid", CategoryId::DeviceId, &e, warnings);
        }
    }
}
