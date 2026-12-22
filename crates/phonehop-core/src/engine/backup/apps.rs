//! Backs up each app: its APKs, its permissions and its data (spec §8.1, §8.6).

use std::collections::BTreeMap;

use crate::category::{app_data, apps, permissions};
use crate::device::{Device, packages};
use crate::engine::backup::BackupRun;
use crate::engine::job_run::megabytes;
use crate::format::{AppRecord, app_key};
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
        app_data::sizes(dev, &names)?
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

pub(crate) fn backup_apps(backup: &mut BackupRun, plan: &AppBackupPlan) -> Vec<AppRecord> {
    let mut records = Vec::new();
    if !(plan.with_apks || plan.with_permissions || plan.with_data) {
        return records; // device IDs alone need no app records
    }
    let encrypted = backup.dir.header().encrypted;
    let dev = backup.run.dev;
    for (index, app) in plan.apps.iter().enumerate() {
        let pkg = app.package().to_string();
        let items = plan.items_of(&pkg);
        if backup.run.has_stopped() {
            for (item, c) in &items {
                backup.run.stopped_before(item, *c);
            }
            continue;
        }
        let details = match packages::package_details(dev, &pkg) {
            Ok(d) => d,
            Err(e) => {
                for (item, c) in &items {
                    backup.run.fail(item, *c, &e);
                }
                continue;
            }
        };
        let mut rec = apps::record_for(app, &details, app_key(&pkg, index, encrypted));
        if plan.with_apks {
            let item = format!("apps:{pkg}");
            let series = rec.apk_series();
            backup.run.started(&item, app.apk_bytes());
            match backup.write_series(&item, &series, CategoryId::Apps, app.apk_bytes(), |w, p| {
                apps::backup(dev, app, w, p)
            }) {
                Ok(stats) => {
                    rec.apks = stats.names;
                    rec.apk_bytes = stats.bytes;
                    let detail = format!("{} ({})", rec.version_name, megabytes(rec.apk_bytes));
                    backup
                        .run
                        .done(&item, CategoryId::Apps, detail, stats.warnings);
                }
                Err(e) => {
                    rec.apks.clear();
                    backup.run.fail(&item, CategoryId::Apps, &e);
                }
            }
        }
        if plan.with_permissions {
            rec.permissions = permissions::recorded(&details);
            let detail = format!("{} granted permissions", rec.permissions.len());
            backup.run.done(
                &format!("permissions:{pkg}"),
                CategoryId::Permissions,
                detail,
                Vec::new(),
            );
        }
        if plan.with_data {
            let item = format!("appdata:{pkg}");
            if !backup.run.stopped_before(&item, CategoryId::AppData) {
                let est = plan.data_bytes.get(&pkg).copied().unwrap_or(0);
                let series = rec.data_series();
                backup.run.started(&item, est);
                match backup.write_series(&item, &series, CategoryId::AppData, est, |w, p| {
                    app_data::backup(dev, &pkg, w, p)
                }) {
                    Ok(stats) => {
                        rec.data_bytes = stats.bytes;
                        let detail = format!("{} files, {}", stats.files, megabytes(stats.bytes));
                        backup
                            .run
                            .done(&item, CategoryId::AppData, detail, stats.warnings);
                    }
                    Err(e) => backup.run.fail(&item, CategoryId::AppData, &e),
                }
            }
        }
        records.push(rec);
    }
    records
}
