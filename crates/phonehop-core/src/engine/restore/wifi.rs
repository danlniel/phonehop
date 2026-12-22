//! Adds the backup's Wi-Fi networks to the phone (spec §8.6): Android 11 or later.

use crate::category::wifi;
use crate::engine::RestorePlan;
use crate::engine::job_run::Ctx;
use crate::format::BackupDir;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

pub(crate) fn restore_wifi(ctx: &mut Ctx<'_, '_>, dir: &BackupDir, plan: &RestorePlan) {
    if plan.wifi.is_empty() || ctx.stopped_before("wifi", CategoryId::Wifi) {
        return;
    }
    let dev = ctx.dev;
    ctx.started("wifi", 0);
    let result =
        wifi::read_backup(dir.series(&plan.wifi)).and_then(|b| wifi::restore(dev, &b.networks));
    match result {
        Ok(s) if s.failed.is_empty() => ctx.done(
            "wifi",
            CategoryId::Wifi,
            format!("{} networks added", s.added),
            Vec::new(),
        ),
        Ok(s) => {
            let warnings = s
                .failed
                .iter()
                .map(|(n, why)| format!("{n}: {why}"))
                .collect();
            ctx.finish(ItemReport {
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
        Err(e) => ctx.fail("wifi", CategoryId::Wifi, &e),
    }
}
