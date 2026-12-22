//! Backs up the device ID of each app (spec §8.6).

use crate::category::device_id;
use crate::engine::BackupJob;
use crate::engine::backup::apps::AppBackupPlan;
use crate::engine::job_run::{Ctx, SeriesSpec, write_series};
use crate::format::{BackupDir, PartInfo};
use crate::model::category::CategoryId;

pub(crate) fn backup_device_ids(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &BackupJob<'_>,
    plan: &AppBackupPlan,
    parts: &mut Vec<PartInfo>,
) {
    if ctx.stopped_before("deviceid", CategoryId::DeviceId) {
        return;
    }
    let dev = ctx.dev;
    let spec = SeriesSpec {
        series: "deviceid",
        category: CategoryId::DeviceId,
        level: job.level,
        split_bytes: job.split_bytes,
        item: "deviceid",
        bytes_total: 0,
    };
    let packages: Vec<String> = plan.apps.iter().map(|a| a.package().to_string()).collect();
    ctx.started("deviceid", 0);
    match write_series(ctx, dir, spec, |w, _| device_id::backup(dev, &packages, w)) {
        Ok((ids, p)) => {
            parts.extend(p);
            let detail = format!("{} app device IDs", ids.len());
            ctx.done("deviceid", CategoryId::DeviceId, detail, Vec::new());
        }
        Err(e) => ctx.fail("deviceid", CategoryId::DeviceId, &e),
    }
}
