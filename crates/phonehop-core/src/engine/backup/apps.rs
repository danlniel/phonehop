//! Backs up each app: its APKs, its permissions and its data (spec §8.1, §8.6).

use std::collections::BTreeMap;

use crate::category::shared_storage::TopFolder;
use crate::category::{app_data, apps, permissions};
use crate::device::{Device, packages};
use crate::engine::backup::BackupRun;
use crate::engine::job_run::megabytes;
use crate::format::{AppRecord, app_key};
use crate::model::category::CategoryId;
use crate::model::package_name::valid_package;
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

    /// One app's items: name and category.
    pub fn items_of(&self, pkg: &str) -> Vec<(String, CategoryId)> {
        let picked = [
            (CategoryId::Apps, self.with_apks),
            (CategoryId::Permissions, self.with_permissions),
            (CategoryId::AppData, self.with_data),
        ];
        let picked = picked.into_iter().filter(|(_, with)| *with);
        picked.map(|(c, _)| (c.item(pkg), c)).collect()
    }

    pub fn items(&self) -> Vec<(String, CategoryId)> {
        let apps = self.apps.iter();
        apps.flat_map(|a| self.items_of(a.package())).collect()
    }
}

/// `media_unclear`: the phone does not say which apps have media, or not of all.
pub(crate) fn plan_backup(
    dev: &dyn Device,
    selected: &[CategoryId],
    only_apps: Option<&[String]>,
    app_media: &[TopFolder],
    media_unclear: bool,
) -> Result<AppBackupPlan> {
    let with_apks = selected.contains(&CategoryId::Apps);
    let with_permissions = selected.contains(&CategoryId::Permissions);
    let with_data = selected.contains(&CategoryId::AppData);
    let need_list =
        with_apks || with_permissions || with_data || selected.contains(&CategoryId::DeviceId);
    // Also an app of the phone's maker, or one that was removed, can have media.
    let has_media = |app: &String| {
        let item = CategoryId::AppMedia.item(app);
        app_media
            .iter()
            .any(|f| f.category.folder_item(&f.name) == item)
    };
    let mut named = only_apps.unwrap_or_default().iter();
    let unproven = selected.contains(&CategoryId::AppMedia) && named.any(|app| !has_media(app));
    if !need_list && !unproven {
        return Ok(AppBackupPlan::default());
    }
    let mut list = packages::list_apps(dev)?;
    if let Some(only) = only_apps {
        let listed = |p: &String| list.iter().any(|a| a.package() == p.as_str());
        let mut unknown: Vec<&String> = only.iter().collect();
        unknown.retain(|p| !has_media(p) && !listed(p));
        if media_unclear && !unknown.is_empty() {
            let on_phone = packages::installed_versions(dev)?;
            unknown.retain(|p| !on_phone.contains_key(*p));
        }
        if let Some(p) = unknown.first() {
            return Err(Error::Usage(format!(
                "app {p} is not on this phone (see `phonehop check --apps`)"
            )));
        }
        list.retain(|a| only.iter().any(|p| p == a.package()));
    }
    if !need_list {
        return Ok(AppBackupPlan::default());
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
    let journal = &backup.job.journal;
    // Copying an app's data stops the app first; Android then switches off its keyboard and
    // accessibility services. They are put back after the last app.
    let mut kept = app_data::KeptSettings::default();
    let stops = plan.with_data && !plan.apps.is_empty();
    if stops {
        let noted = backup
            .run
            .retry("", || app_data::keep_settings(dev, journal, &mut kept));
        if let Err(e) = noted {
            backup.run.notice(format!(
                "the keyboard and accessibility settings could not be noted, so they are not put back if stopping an app changes them: {e}"
            ));
        }
    }
    let mut stopped = 0;
    for (index, app) in plan.apps.iter().enumerate() {
        let pkg = app.package().to_string();
        let items = plan.items_of(&pkg);
        if backup.run.has_stopped() {
            for (item, c) in &items {
                backup.run.stopped_before(item, *c);
            }
            continue;
        }
        // Hours may have passed since the list: the store may have updated the app, which
        // moves its files, or the user removed it.
        let now = backup.run.retry("", || {
            let apks = packages::apk_files(dev, &pkg)?;
            let details = match &apks {
                Some(_) => Some(packages::package_details(dev, &pkg)?),
                None => None,
            };
            Ok(apks.zip(details))
        });
        let (app, details) = match now {
            Ok(Some((files, details))) => {
                let listed = app.listed.clone();
                let packages::AppFiles { apks, unseen } = files;
                let app = packages::PhoneApp {
                    listed,
                    apks,
                    unseen,
                };
                (&app.clone(), details)
            }
            Ok(None) => {
                for (item, c) in &items {
                    let reason = "the app was removed from the phone during the backup";
                    backup.run.skipped(item, *c, reason.into());
                }
                continue;
            }
            Err(e) => {
                for (item, c) in &items {
                    backup.run.fail(item, *c, &e);
                }
                continue;
            }
        };
        let mut rec = apps::record_for(app, &details, app_key(&pkg, index, encrypted));
        // `pm` names any text as the installer. Restoring with a name that is no app helps
        // nothing, and phonehop 0.2.0 and older refuse such an app altogether.
        let mut odd_installer = None;
        if let Some(i) = rec.installer.take_if(|i| !valid_package(i)) {
            odd_installer = Some(format!(
                "its installer \"{}\" is no app, so it is restored without a store",
                i.escape_debug()
            ));
        }
        if plan.with_apks {
            let item = CategoryId::Apps.item(&pkg);
            let series = rec.apk_series();
            backup.run.started(&item, app.apk_bytes());
            match backup.write_series(&item, &series, CategoryId::Apps, app.apk_bytes(), |w, p| {
                apps::backup(dev, app, w, p)
            }) {
                Ok(stats) => {
                    rec.apks = stats.names;
                    rec.apk_bytes = stats.bytes;
                    let detail = format!("{} ({})", rec.version_name, megabytes(rec.apk_bytes));
                    let mut warnings = stats.warnings;
                    warnings.extend(odd_installer);
                    backup.run.done(&item, CategoryId::Apps, detail, warnings);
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
                &CategoryId::Permissions.item(&pkg),
                CategoryId::Permissions,
                detail,
                Vec::new(),
            );
        }
        if plan.with_data {
            let item = CategoryId::AppData.item(&pkg);
            if !backup.run.stopped_before(&item, CategoryId::AppData) {
                let est = plan.data_bytes.get(&pkg).copied().unwrap_or(0);
                let series = rec.data_series();
                backup.run.started(&item, est);
                stopped += 1;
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
    if stops {
        let put = backup
            .run
            .retry("", || app_data::put_back(dev, journal, &kept));
        if let Err(e) = put {
            backup.run.notice(format!(
                "the keyboard and accessibility settings could not be put back: {e}; the next phonehop run does it"
            ));
        }
    }
    match stopped {
        0 => {}
        1 => backup.run.notice("Android stopped 1 app to copy its data. It gets no alarms or messages until you open it once.".into()),
        n => backup.run.notice(format!(
            "Android stopped {n} apps to copy their data. They get no alarms or messages until you open them once."
        )),
    }
    records
}
