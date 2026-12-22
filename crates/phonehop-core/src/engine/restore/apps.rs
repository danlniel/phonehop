//! Installs apps, then grants permissions, then restores app data (spec §8.2, §8.6).

use std::collections::BTreeSet;

use crate::category::apps::InstallDecision;
use crate::category::{app_data, apps, permissions};
use crate::device::packages;
use crate::engine::job_run::{Ctx, mb, with_retry, with_retry_steps};
use crate::engine::{RestoreJob, RestorePlan};
use crate::format::{AppRecord, BackupDir};
use crate::journal::{self, Change};
use crate::model::capability::{Reason, app_restore_state};
use crate::model::category::CategoryId;

pub(crate) fn item_names(plan: &RestorePlan) -> Vec<String> {
    let mut v = Vec::new();
    if plan.wants(CategoryId::Apps) {
        v.extend(
            plan.apps
                .iter()
                .filter(|a| plan.app_parts.contains_key(&a.apk_series()))
                .map(|a| format!("apps:{}", a.package)),
        );
    }
    if plan.wants(CategoryId::Permissions) {
        v.extend(
            plan.apps
                .iter()
                .filter(|a| !a.permissions.is_empty())
                .map(|a| format!("permissions:{}", a.package)),
        );
    }
    if plan.wants(CategoryId::AppData) {
        v.extend(
            plan.apps
                .iter()
                .filter(|a| plan.app_parts.contains_key(&a.data_series()))
                .map(|a| format!("appdata:{}", a.package)),
        );
    }
    v
}

/// Installs (Play Protect paused around them when asked), then permissions, then app data
/// (spec §8.2 steps 1–3). Returns the packages whose install failed.
pub(crate) fn restore_apps(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
) -> BTreeSet<String> {
    // An older app that stays on the phone because its update failed may be someone else's.
    let mut not_updated: BTreeSet<String> = BTreeSet::new();
    if plan.installs() == 0 && plan.permission_apps() == 0 && plan.data_apps() == 0 {
        return not_updated;
    }
    let dev = ctx.dev;
    let sdk = dev.info().sdk;
    let mut installed = match packages::installed_versions(dev) {
        Ok(v) => v,
        Err(e) => {
            for n in item_names(plan) {
                let c = n
                    .split(':')
                    .next()
                    .and_then(CategoryId::from_id)
                    .unwrap_or(CategoryId::Apps);
                ctx.fail(&n, c, &e);
            }
            return not_updated;
        }
    };

    if plan.wants(CategoryId::Apps) {
        let todo: Vec<&AppRecord> = plan
            .apps
            .iter()
            .filter(|a| plan.app_parts.contains_key(&a.apk_series()))
            .collect();
        let installs = todo
            .iter()
            .filter(|a| {
                apps::decide(a, installed.get(&a.package).copied(), sdk) == InstallDecision::Install
            })
            .count();
        let mut paused = None;
        if job.pause_play_protect && installs > 0 {
            match apps::pause_play_protect(dev, &job.journal) {
                Ok(id) => paused = id,
                Err(e) => ctx.notice(format!("Play Protect could not be paused: {e}")),
            }
        }
        for rec in todo {
            let item = format!("apps:{}", rec.package);
            if ctx.stopped_before(&item, CategoryId::Apps) {
                continue;
            }
            let parts = &plan.app_parts[&rec.apk_series()];
            match apps::decide(rec, installed.get(&rec.package).copied(), sdk) {
                InstallDecision::NeedsNewerAndroid => {
                    let s =
                        app_restore_state(CategoryId::Apps, &rec.package, rec.min_sdk, dev.info());
                    let reason = format!(
                        "{}: {}",
                        Reason::NeedsNewerAndroid.message(),
                        s.detail.unwrap_or_default()
                    );
                    ctx.skipped(&item, CategoryId::Apps, reason);
                }
                InstallDecision::SameInstalled => ctx.skipped(
                    &item,
                    CategoryId::Apps,
                    format!("the phone already has version {}", rec.version_name),
                ),
                InstallDecision::NewerInstalled(v) => ctx.skipped(
                    &item,
                    CategoryId::Apps,
                    format!("the phone has a newer version (version code {v})"),
                ),
                InstallDecision::Install => {
                    let with_installer = rec
                        .installer
                        .as_ref()
                        .is_some_and(|i| installed.contains_key(i));
                    ctx.started(&item, rec.apk_bytes);
                    let result = with_retry_steps(ctx, &item, rec.apk_bytes, |step| {
                        apps::install(
                            dev,
                            &job.journal,
                            dir.series(parts),
                            rec,
                            with_installer,
                            job.install_notice_after,
                            step,
                        )
                    });
                    match result {
                        Ok(()) => {
                            installed.insert(rec.package.clone(), rec.version_code);
                            let mut warnings = Vec::new();
                            if let (Some(i), false) = (&rec.installer, with_installer) {
                                warnings.push(format!(
                                    "installed without its store: {i} is not on this phone"
                                ));
                            }
                            let detail = format!("{} installed", rec.version_name);
                            ctx.done(&item, CategoryId::Apps, detail, warnings);
                        }
                        Err(e) => {
                            not_updated.insert(rec.package.clone());
                            ctx.fail(&item, CategoryId::Apps, &e);
                        }
                    }
                }
            }
        }
        if let Some(id) = paused {
            if let Err(e) = journal::undo_now(dev, &job.journal, id) {
                ctx.notice(format!(
                    "Play Protect could not be switched back on: {e}; the next phonehop run does it"
                ));
            }
        }
    }

    if plan.wants(CategoryId::Permissions) {
        for rec in plan.apps.iter().filter(|a| !a.permissions.is_empty()) {
            let item = format!("permissions:{}", rec.package);
            if ctx.stopped_before(&item, CategoryId::Permissions) {
                continue;
            }
            if !installed.contains_key(&rec.package) {
                ctx.skipped(
                    &item,
                    CategoryId::Permissions,
                    "the app is not installed".into(),
                );
                continue;
            }
            if not_updated.contains(&rec.package) {
                ctx.skipped(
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
                    ctx.fail(&item, CategoryId::Permissions, &e);
                    continue;
                }
            };
            match permissions::grant_all(dev, &rec.package, &rec.permissions, &requested) {
                Ok(s) => ctx.done(
                    &item,
                    CategoryId::Permissions,
                    format!("{} of {} granted", s.granted, s.total),
                    s.warnings,
                ),
                Err(e) => ctx.fail(&item, CategoryId::Permissions, &e),
            }
        }
    }

    if plan.wants(CategoryId::AppData) {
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
    not_updated
}
