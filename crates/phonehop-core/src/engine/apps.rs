//! The engine's app steps (spec §8.1, §8.2, §8.6): per app its APKs, permissions and data.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    BackupJob, Ctx, RestoreJob, RestorePlan, SeriesSpec, mb, with_retry, with_retry_steps,
    write_series,
};
use crate::category::apps::InstallDecision;
use crate::category::{app_data, apps, permissions};
use crate::device::{Device, packages};
use crate::format::{AppRecord, BackupDir, PartInfo, app_key};
use crate::journal::{self, Change};
use crate::model::capability::{Reason, app_restore_state};
use crate::model::category::CategoryId;
use crate::{Error, Result};

/// What a backup does for apps, decided before anything is written.
#[derive(Debug, Default)]
pub(crate) struct AppBackupPlan {
    pub apps: Vec<packages::PhoneApp>,
    pub data_bytes: BTreeMap<String, u64>,
    pub with_apks: bool,
    pub with_permissions: bool,
    pub with_data: bool,
}

impl AppBackupPlan {
    pub fn bytes(&self) -> u64 {
        let apks: u64 = if self.with_apks {
            self.apps.iter().map(packages::PhoneApp::apk_bytes).sum()
        } else {
            0
        };
        let data: u64 = if self.with_data {
            self.data_bytes.values().sum()
        } else {
            0
        };
        apks + data
    }

    pub fn items_of(&self, pkg: &str) -> Vec<(String, CategoryId)> {
        let mut v = Vec::new();
        if self.with_apks {
            v.push((format!("apps:{pkg}"), CategoryId::Apps));
        }
        if self.with_permissions {
            v.push((format!("permissions:{pkg}"), CategoryId::Permissions));
        }
        if self.with_data {
            v.push((format!("appdata:{pkg}"), CategoryId::AppData));
        }
        v
    }

    pub fn item_names(&self) -> Vec<String> {
        self.apps
            .iter()
            .flat_map(|a| self.items_of(a.package()))
            .map(|(n, _)| n)
            .collect()
    }
}

pub(crate) fn plan_backup(
    dev: &dyn Device,
    selected: &[CategoryId],
    only_apps: Option<&[String]>,
) -> Result<AppBackupPlan> {
    let with_apks = selected.contains(&CategoryId::Apps);
    let with_permissions = selected.contains(&CategoryId::Permissions);
    let with_data = selected.contains(&CategoryId::AppData);
    let need_list =
        with_apks || with_permissions || with_data || selected.contains(&CategoryId::DeviceId);
    if !need_list {
        return Ok(AppBackupPlan::default());
    }
    let mut list = packages::list_apps(dev)?;
    if let Some(only) = only_apps {
        if let Some(p) = only
            .iter()
            .find(|p| !list.iter().any(|a| a.package() == p.as_str()))
        {
            return Err(Error::Usage(format!(
                "app {p} is not on this phone (see `phonehop check --apps`)"
            )));
        }
        list.retain(|a| only.iter().any(|p| p == a.package()));
    }
    let data_bytes = if with_data {
        let names: Vec<String> = list.iter().map(|a| a.package().to_string()).collect();
        app_data::data_sizes(dev, &names)?
    } else {
        BTreeMap::new()
    };
    Ok(AppBackupPlan {
        apps: list,
        data_bytes,
        with_apks,
        with_permissions,
        with_data,
    })
}

pub(crate) fn backup_apps(
    ctx: &mut Ctx<'_, '_>,
    dir: &BackupDir,
    job: &BackupJob<'_>,
    plan: &AppBackupPlan,
    parts: &mut Vec<PartInfo>,
) -> Vec<AppRecord> {
    let mut records = Vec::new();
    if !(plan.with_apks || plan.with_permissions || plan.with_data) {
        return records; // device IDs alone need no app records
    }
    let encrypted = dir.header().encrypted;
    let dev = ctx.dev;
    for (index, app) in plan.apps.iter().enumerate() {
        let pkg = app.package().to_string();
        let items = plan.items_of(&pkg);
        if ctx.stopped.is_some() {
            for (item, c) in &items {
                ctx.stopped_before(item, *c);
            }
            continue;
        }
        let details = match packages::package_details(dev, &pkg) {
            Ok(d) => d,
            Err(e) => {
                for (item, c) in &items {
                    ctx.fail(item, *c, &e);
                }
                continue;
            }
        };
        let mut rec = apps::record_for(app, &details, app_key(&pkg, index, encrypted));
        if plan.with_apks {
            let item = format!("apps:{pkg}");
            let series = rec.apk_series();
            ctx.started(&item, app.apk_bytes());
            let spec = SeriesSpec {
                series: &series,
                category: CategoryId::Apps,
                level: job.level,
                split_bytes: job.split_bytes,
                item: &item,
                bytes_total: app.apk_bytes(),
            };
            match write_series(ctx, dir, spec, |w, p| apps::backup_apks(dev, app, w, p)) {
                Ok((stats, p)) => {
                    rec.apks = stats.names;
                    rec.apk_bytes = stats.bytes;
                    parts.extend(p);
                    let detail = format!("{} ({})", rec.version_name, mb(rec.apk_bytes));
                    ctx.done(&item, CategoryId::Apps, detail, stats.warnings);
                }
                Err(e) => {
                    rec.apks.clear();
                    ctx.fail(&item, CategoryId::Apps, &e);
                }
            }
        }
        if plan.with_permissions {
            rec.permissions = permissions::recorded(&details);
            let detail = format!("{} granted permissions", rec.permissions.len());
            ctx.done(
                &format!("permissions:{pkg}"),
                CategoryId::Permissions,
                detail,
                Vec::new(),
            );
        }
        if plan.with_data {
            let item = format!("appdata:{pkg}");
            if !ctx.stopped_before(&item, CategoryId::AppData) {
                let est = plan.data_bytes.get(&pkg).copied().unwrap_or(0);
                let series = rec.data_series();
                ctx.started(&item, est);
                let spec = SeriesSpec {
                    series: &series,
                    category: CategoryId::AppData,
                    level: job.level,
                    split_bytes: job.split_bytes,
                    item: &item,
                    bytes_total: est,
                };
                match write_series(ctx, dir, spec, |w, p| {
                    app_data::backup_data(dev, &pkg, w, p)
                }) {
                    Ok((stats, p)) => {
                        rec.data_bytes = stats.bytes;
                        parts.extend(p);
                        let detail = format!("{} files, {}", stats.files, mb(stats.bytes));
                        ctx.done(&item, CategoryId::AppData, detail, stats.warnings);
                    }
                    Err(e) => ctx.fail(&item, CategoryId::AppData, &e),
                }
            }
        }
        records.push(rec);
    }
    records
}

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
                            dir.root(),
                            parts,
                            dir.password(),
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
                app_data::restore_data(
                    dev,
                    &job.journal,
                    &rec.package,
                    dir.root(),
                    parts,
                    dir.password(),
                    p,
                )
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
