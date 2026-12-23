//! Grants the permissions the apps had on the old phone (spec §8.2 step 2). An app the phone
//! granted none of them has failed; single refusals are warnings (spec §8.6).

use std::collections::{BTreeMap, BTreeSet};

use crate::category::permissions;
use crate::device::packages;
use crate::engine::RestorePlan;
use crate::engine::job_run::JobRun;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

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
    // The reason for a phone that refuses every grant is told once, not per app.
    let mut hinted = false;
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
        let granted = run.retry(&item, || {
            let requested = packages::package_details(dev, &rec.package)?.requested;
            permissions::grant_all(dev, &rec.package, &rec.permissions, &requested)
        });
        match granted {
            Ok(s) if s.sent == 0 => run.skipped(
                &item,
                CategoryId::Permissions,
                "this version of the app asks for none of these permissions".into(),
            ),
            Ok(s) if s.granted == 0 => {
                if !hinted && s.warnings.iter().any(|w| permissions::refused_over_usb(w)) {
                    hinted = true;
                    run.notice(format!(
                        "The phone refused to grant permissions over USB. {}",
                        permissions::USB_SECURITY_HINT
                    ));
                }
                run.finish(ItemReport {
                    item,
                    category: CategoryId::Permissions,
                    outcome: Outcome::Failed {
                        error: format!("the phone granted 0 of {} permissions", s.total),
                    },
                    warnings: s.warnings,
                });
            }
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
