//! Grants the permissions the apps had on the old phone (spec §8.2 step 2).

use std::collections::{BTreeMap, BTreeSet};

use crate::category::permissions;
use crate::device::packages;
use crate::engine::RestorePlan;
use crate::engine::job_run::JobRun;
use crate::model::category::CategoryId;

pub(crate) fn restore_permissions(
    run: &mut JobRun,
    plan: &RestorePlan,
    installed: &BTreeMap<String, u64>,
    failed_installs: &BTreeSet<String>,
) {
    if !plan.wants(CategoryId::Permissions) {
        return;
    }
    let dev = run.dev;
    for rec in plan.apps.iter().filter(|a| !a.permissions.is_empty()) {
        let item = CategoryId::Permissions.item(&rec.package);
        if run.stopped_before(&item, CategoryId::Permissions) {
            continue;
        }
        if !installed.contains_key(&rec.package) {
            run.skipped(
                &item,
                CategoryId::Permissions,
                "the app is not installed".into(),
            );
            continue;
        }
        if failed_installs.contains(&rec.package) {
            run.skipped(
                &item,
                CategoryId::Permissions,
                "the backup's version of the app could not be installed".into(),
            );
            continue;
        }
        // Only what the installed version asks for can be granted (API 37: `pm grant` of
        // anything else exits 0 and grants nothing).
        let requested = match packages::package_details(dev, &rec.package) {
            Ok(d) => d.requested,
            Err(e) => {
                run.fail(&item, CategoryId::Permissions, &e);
                continue;
            }
        };
        match permissions::grant_all(dev, &rec.package, &rec.permissions, &requested) {
            Ok(s) => run.done(
                &item,
                CategoryId::Permissions,
                format!("{} of {} granted", s.granted, s.total),
                s.warnings,
            ),
            Err(e) => run.fail(&item, CategoryId::Permissions, &e),
        }
    }
}
