//! Replaces the data of the backup's apps (spec §8.2 step 3): root, confirmed.

use std::collections::BTreeMap;

use crate::category::app_data;
use crate::engine::job_run::{Ctx, mb, with_retry};
use crate::engine::{RestoreJob, RestorePlan};
use crate::format::BackupDir;
use crate::journal::Change;
use crate::model::category::CategoryId;

pub(crate) fn restore_app_data(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
    installed: &BTreeMap<String, u64>,
) {
    if !plan.wants(CategoryId::AppData) {
        return;
    }
    let dev = ctx.dev;
    for rec in plan
        .apps
        .iter()
        .filter(|a| plan.app_parts.contains_key(&a.data_series()))
    {
        let item = format!("appdata:{}", rec.package);
        if ctx.stopped_before(&item, CategoryId::AppData) {
            continue;
        }
        if !job.confirm_app_data {
            ctx.skipped(
                &item,
                CategoryId::AppData,
                "needs confirmation (--yes)".into(),
            );
            continue;
        }
        let Some(&have) = installed.get(&rec.package) else {
            ctx.skipped(
                &item,
                CategoryId::AppData,
                "the app is not installed".into(),
            );
            continue;
        };
        // Android apps cannot read data of a newer version of themselves.
        if have < rec.version_code {
            ctx.skipped(
                &item,
                CategoryId::AppData,
                format!(
                    "the phone has an older version of this app ({have}) than the backup ({}); its data was left as it is",
                    rec.version_code
                ),
            );
            continue;
        }
        let mut warnings = Vec::new();
        if have > rec.version_code {
            warnings.push(format!(
                "data of version {} went into the newer version on this phone",
                rec.version_name
            ));
        }
        let parts = &plan.app_parts[&rec.data_series()];
        ctx.started(&item, rec.data_bytes);
        let result = with_retry(ctx, &item, rec.data_bytes, |p| {
            app_data::restore_data(dev, &job.journal, &rec.package, dir.series(parts), p)
        });
        match result {
            Ok(s) => {
                warnings.extend(s.warnings);
                let detail = format!("{} files, {}", s.files, mb(s.bytes));
                ctx.done(&item, CategoryId::AppData, detail, warnings);
            }
            Err(e) => {
                let half_done = job
                    .journal
                    .pending(&dev.info().serial)
                    .unwrap_or_default()
                    .iter()
                    .any(|e| matches!(&e.change, Change::AppDataRestore { package } if *package == rec.package));
                let warnings = if half_done {
                    vec!["its data on the phone may be only partly replaced: restore it again or clear the app's data".into()]
                } else {
                    Vec::new()
                };
                ctx.fail_with(&item, CategoryId::AppData, &e, warnings);
            }
        }
    }
}
