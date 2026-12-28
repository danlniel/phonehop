//! Adds the backup's Wi-Fi networks to the phone (spec §8.6): Android 11 or later.

use crate::category::wifi;
use crate::engine::job_run::JobRun;
use crate::engine::restore::parts::Parts;
use crate::engine::{RestoreJob, RestorePlan};
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

pub(crate) fn restore_wifi(
    run: &mut JobRun,
    src: &dyn Parts,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
) {
    if plan.wifi.is_empty() || run.stopped_before("wifi", CategoryId::Wifi) {
        return;
    }
    let dev = run.dev;
    run.started("wifi", 0);
    let result = run
        .retry("wifi", || {
            let got = src.get(&plan.wifi, &mut |_| {})?;
            let read = wifi::read_backup(src.reader(&got));
            src.done_with(&got);
            read
        })
        .and_then(|b| {
            let s = run.retry("wifi", || wifi::restore(dev, &b.networks))?;
            Ok((b, s))
        });
    let (b, s) = match result {
        Ok(r) => r,
        Err(e) => return run.fail("wifi", CategoryId::Wifi, &e),
    };
    let mut warnings = src.warnings();
    warnings.extend(s.failed.iter().map(|(n, why)| format!("{n}: {why}")));
    // The device ID restore stops Android next, and loses what it has not saved by then.
    if !plan.deviceid.is_empty() && job.restarts_for_device_ids() {
        let added: Vec<wifi::Network> = b
            .networks
            .into_iter()
            .filter(|n| !s.failed.iter().any(|(f, _)| *f == n.ssid))
            .collect();
        let timeout = job.wifi_save_timeout;
        match run.retry("wifi", || wifi::wait_until_saved(dev, &added, timeout)) {
            Ok(missing) => warnings.extend(missing.into_iter().map(|n| {
                format!("{n}: Android had not saved it yet when phonehop went on to the device IDs, whose restore restarts its screen, so it may be gone: look on the phone")
            })),
            Err(e) => warnings.push(format!(
                "could not see whether Android had saved the networks before phonehop went on to the device IDs, whose restore restarts its screen: {e}"
            )),
        }
    }
    if s.failed.is_empty() {
        let detail = format!("{} networks added", s.added);
        return run.done("wifi", CategoryId::Wifi, detail, warnings);
    }
    run.finish(ItemReport {
        item: "wifi".into(),
        category: CategoryId::Wifi,
        outcome: Outcome::Failed {
            error: format!(
                "{} of {} networks could not be added",
                s.failed.len(),
                s.failed.len() as u64 + s.added
            ),
        },
        warnings,
    });
}
