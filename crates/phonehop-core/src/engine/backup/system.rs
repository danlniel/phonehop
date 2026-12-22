//! Backs up Wi-Fi networks and device IDs (spec §8.6).

use crate::category::{device_id, wifi};
use crate::engine::BackupJob;
use crate::engine::backup::apps::AppBackupPlan;
use crate::engine::job_run::{Ctx, SeriesSpec, write_series};
use crate::format::{BackupDir, PartInfo};
use crate::model::category::CategoryId;

pub(crate) fn item_names(selected: &[CategoryId]) -> Vec<String> {
    [CategoryId::Wifi, CategoryId::DeviceId]
        .into_iter()
        .filter(|c| selected.contains(c))
        .map(|c| c.id().to_string())
        .collect()
}

pub(crate) fn backup_system(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &BackupJob<'_>,
    selected: &[CategoryId],
    plan: &AppBackupPlan,
    parts: &mut Vec<PartInfo>,
) {
    let dev = ctx.dev;
    let spec = |series: &'static str, category| SeriesSpec {
        series,
        category,
        level: job.level,
        split_bytes: job.split_bytes,
        item: series,
        bytes_total: 0,
    };
    if selected.contains(&CategoryId::Wifi) && !ctx.stopped_before("wifi", CategoryId::Wifi) {
        ctx.started("wifi", 0);
        match write_series(ctx, dir, spec("wifi", CategoryId::Wifi), |w, _| {
            wifi::backup(dev, w)
        }) {
            Ok((b, p)) => {
                parts.extend(p);
                let warnings = b
                    .skipped
                    .iter()
                    .map(|s| format!("not backed up: {s}"))
                    .collect();
                let detail = format!("{} networks", b.networks.len());
                ctx.done("wifi", CategoryId::Wifi, detail, warnings);
            }
            Err(e) => ctx.fail("wifi", CategoryId::Wifi, &e),
        }
    }
    if selected.contains(&CategoryId::DeviceId)
        && !ctx.stopped_before("deviceid", CategoryId::DeviceId)
    {
        let packages: Vec<String> = plan.apps.iter().map(|a| a.package().to_string()).collect();
        ctx.started("deviceid", 0);
        match write_series(ctx, dir, spec("deviceid", CategoryId::DeviceId), |w, _| {
            device_id::backup(dev, &packages, w)
        }) {
            Ok((ids, p)) => {
                parts.extend(p);
                let detail = format!("{} app device IDs", ids.len());
                ctx.done("deviceid", CategoryId::DeviceId, detail, Vec::new());
            }
            Err(e) => ctx.fail("deviceid", CategoryId::DeviceId, &e),
        }
    }
}
