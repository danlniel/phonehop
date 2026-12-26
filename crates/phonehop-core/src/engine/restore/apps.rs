//! Installs the backup's apps (spec §8.2 step 1, §8.6).

use std::collections::{BTreeMap, BTreeSet};

use crate::category::apps::{self, InstallDecision};
use crate::category::permissions;
use crate::device::packages;
use crate::engine::job_run::JobRun;
use crate::engine::restore::parts::Parts;
use crate::engine::{RestoreJob, RestorePlan};
use crate::format::AppRecord;
use crate::model::capability::{Reason, app_restore_state};
use crate::model::category::CategoryId;
use crate::model::event::StepProgress;
use crate::model::package_name::valid_package;
use crate::model::source::Source;

/// The apps on the phone, by version code. None when no app, permission or app data is to be
/// restored, or when the phone does not say: then each of those items has failed.
pub(crate) fn installed_apps(
    run: &mut JobRun,
    plan: &RestorePlan,
) -> Option<BTreeMap<String, u64>> {
    if plan.installs() == 0 && plan.permission_apps() == 0 && plan.data_apps() == 0 {
        return None;
    }
    let dev = run.dev;
    match run.retry("", || packages::installed_versions(dev)) {
        Ok(v) => Some(v),
        Err(e) => {
            for (item, category) in plan.items() {
                // App media does not need the list: it is restored, and reported, later.
                if category.per_app() && category != CategoryId::AppMedia {
                    run.fail(&item, category, &e);
                }
            }
            None
        }
    }
}

/// What the user has to know about app media whose app is not on the phone, or is there but
/// is not the backup's: a warning by item name.
pub(crate) fn media_warnings(
    run: &mut JobRun,
    plan: &RestorePlan,
    failed_installs: &BTreeSet<String>,
    source: Source,
) -> BTreeMap<String, String> {
    let items = plan.items().into_iter();
    // Something else in the folder belongs to no app.
    let apps: Vec<(String, String)> = items
        .filter(|(_, c)| *c == CategoryId::AppMedia)
        .filter_map(|(item, _)| {
            let app = item.split_once(':')?.1.to_string();
            valid_package(&app).then_some((item, app))
        })
        .collect();
    if apps.is_empty() {
        return BTreeMap::new();
    }
    let dev = run.dev;
    // A phone that does not say is no reason for a warning.
    let installed = run.retry("", || packages::installed_versions(dev)).ok();
    let warning = |app: &String| {
        if installed.as_ref().is_some_and(|i| !i.contains_key(app)) {
            Some("the app is not on this phone: install it before you open its media".into())
        } else if failed_installs.contains(app) {
            Some(format!(
                "{} version of this app was not installed: if you remove the app from the phone, Android deletes these files too, so run the {} again afterwards",
                source.its(),
                source.job()
            ))
        } else {
            None
        }
    };
    apps.into_iter()
        .filter_map(|(item, app)| Some((item, warning(&app)?)))
        .collect()
}

/// A store in the backup goes before the apps it installed, so that they are linked to it;
/// also a store that came from another store. Otherwise the order stays.
fn stores_first(apps: Vec<&AppRecord>) -> Vec<&AppRecord> {
    let by_name: BTreeMap<&str, &AppRecord> =
        apps.iter().map(|a| (a.package.as_str(), *a)).collect();
    let mut placed = BTreeSet::new();
    let mut order = Vec::with_capacity(apps.len());
    // Each app is placed once, so a ring of stores ends too.
    let mut stack: Vec<(&AppRecord, bool)> = apps.iter().rev().map(|a| (*a, false)).collect();
    while let Some((app, store_done)) = stack.pop() {
        if store_done {
            order.push(app);
            continue;
        }
        if !placed.insert(app.package.as_str()) {
            continue;
        }
        stack.push((app, true));
        let store = app.installer.as_deref().and_then(|i| by_name.get(i));
        if let Some(store) = store.filter(|s| !placed.contains(s.package.as_str())) {
            stack.push((store, false));
        }
    }
    order
}

/// Installs the apps, with Play Protect paused around them when asked, and adds them to
/// `installed`. Returns the packages whose install failed.
pub(crate) fn restore_apps(
    run: &mut JobRun,
    src: &dyn Parts,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
    installed: &mut BTreeMap<String, u64>,
    usb_hint: &mut bool,
) -> BTreeSet<String> {
    let mut failed_installs: BTreeSet<String> = BTreeSet::new();
    if !plan.wants(CategoryId::Apps) {
        return failed_installs;
    }
    let dev = run.dev;
    let sdk = dev.info().sdk;
    let todo = stores_first(
        plan.apps
            .iter()
            .filter(|a| plan.app_parts.contains_key(&a.apk_series()))
            .collect(),
    );
    let installs = todo
        .iter()
        .filter(|a| {
            apps::decide(a, installed.get(&a.package).copied(), sdk) == InstallDecision::Install
        })
        .count();
    let mut paused = None;
    if job.pause_play_protect && installs > 0 {
        let result = run.retry("", || {
            apps::pause_play_protect(dev, &job.journal, &mut paused)
        });
        if let Err(e) = result {
            let mut notice = format!("Play Protect could not be paused: {e}");
            if !*usb_hint && permissions::refused_over_usb(&e.to_string()) {
                *usb_hint = true;
                notice = format!("{notice}. {}", permissions::usb_security_hint(src.source()));
            }
            run.notice(notice);
        }
    }
    for rec in todo {
        let item = CategoryId::Apps.item(&rec.package);
        if run.stopped_before(&item, CategoryId::Apps) {
            continue;
        }
        let parts = &plan.app_parts[&rec.apk_series()];
        match apps::decide(rec, installed.get(&rec.package).copied(), sdk) {
            InstallDecision::NeedsNewerAndroid => {
                let s = app_restore_state(CategoryId::Apps, &rec.package, rec.min_sdk, dev.info());
                let reason = format!(
                    "{}: {}",
                    Reason::NeedsNewerAndroid.message(),
                    s.detail.unwrap_or_default()
                );
                run.skipped(&item, CategoryId::Apps, reason);
            }
            InstallDecision::SameInstalled => run.skipped(
                &item,
                CategoryId::Apps,
                format!("the phone already has version {}", rec.version_name),
            ),
            InstallDecision::NewerInstalled(v) => run.skipped(
                &item,
                CategoryId::Apps,
                format!("the phone has a newer version (version code {v})"),
            ),
            InstallDecision::Install => {
                // A backup is untrusted: only a valid name of an installed app is sent.
                let store = rec.installer.as_deref();
                let usable = store.filter(|i| valid_package(i));
                let with_installer = usable.is_some_and(|i| installed.contains_key(i));
                let bytes = rec.apk_bytes * src.passes();
                run.started(&item, bytes);
                let result = run.with_retry_steps(&item, bytes, |step| {
                    let got = src.get(parts, &mut |n| step(StepProgress::Bytes(n)))?;
                    let installed = apps::install(
                        dev,
                        &job.journal,
                        src.reader(&got),
                        rec,
                        with_installer,
                        job.install_notice_after,
                        step,
                    );
                    src.done_with(&got);
                    installed
                });
                match result {
                    Ok(()) => {
                        installed.insert(rec.package.clone(), rec.version_code);
                        let mut warnings = src.warnings();
                        match (store, usable) {
                            (Some(i), None) => warnings.push(format!(
                                "installed without a store: {} names \"{}\" as its store, which is no app",
                                src.source().the(),
                                i.escape_debug()
                            )),
                            (_, Some(i)) if !with_installer => warnings.push(format!(
                                "installed without its store: {i} is not on this phone"
                            )),
                            _ => {}
                        }
                        let detail = format!("{} installed", rec.version_name);
                        run.done(&item, CategoryId::Apps, detail, warnings);
                    }
                    Err(e) => {
                        failed_installs.insert(rec.package.clone());
                        run.fail(&item, CategoryId::Apps, &e);
                    }
                }
            }
        }
    }
    if let Some(id) = paused {
        let result = run.retry("", || apps::resume_play_protect(dev, &job.journal, id));
        if let Err(e) = result {
            run.notice(format!(
                "Play Protect could not be switched back on: {e}; the next phonehop run does it"
            ));
        }
    }
    failed_installs
}
