//! Backs up the Wi-Fi networks (spec §8.6).

use crate::category::wifi;
use crate::engine::BackupJob;
use crate::engine::job_run::{Ctx, SeriesSpec, write_series};
use crate::format::{BackupDir, PartInfo};
use crate::model::category::CategoryId;

pub(crate) fn backup_wifi(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &BackupJob<'_>,
    parts: &mut Vec<PartInfo>,
) {
    if ctx.stopped_before("wifi", CategoryId::Wifi) {
        return;
    }
    let dev = ctx.dev;
    let spec = SeriesSpec {
        series: "wifi",
        category: CategoryId::Wifi,
        level: job.level,
        split_bytes: job.split_bytes,
        item: "wifi",
        bytes_total: 0,
    };
    ctx.started("wifi", 0);
    match write_series(ctx, dir, spec, |w, _| wifi::backup(dev, w)) {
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
