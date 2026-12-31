//! A restore, from a backup folder to a phone.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use crate::category::shared_storage::Conflict;
use crate::device::Device;
use crate::device::storage::RESTORE_RESERVE_BYTES;
use crate::engine::RECONNECT_TIMEOUT;
use crate::engine::any_backup::AnyBackup;
use crate::engine::job_run::JobRun;
use crate::engine::restore::incomplete::Incomplete;
use crate::engine::restore::parts::Parts;
use crate::engine::restore::plan::{RestorePlan, plan_restore};
pub(in crate::engine) use crate::engine::restore::shared_storage::Folders;
use crate::engine::selection::nothing_to_do;
use crate::format::Password;
use crate::journal::Journal;
use crate::model::category::CategoryId;
use crate::model::event::{Event, EventSink};
use crate::model::report::{ItemReport, Outcome, Report};
use crate::stop::StopFlag;
use crate::{Error, Result};

mod app_data;
mod apps;
mod device_id;
pub(super) mod incomplete;
pub(super) mod parts;
mod permissions;
mod phone_data;
pub(super) mod plan;
mod shared_storage;
mod wifi;

pub struct RestoreJob<'a> {
    pub device: &'a dyn Device,
    pub backup: PathBuf,
    pub password: Option<Password>,
    pub only: Option<Vec<CategoryId>>,
    pub conflict: Conflict,
    pub reconnect_timeout: Duration,
    pub space_reserve: u64,
    pub journal: Journal,
    /// Packages to restore (None: every app in the backup).
    pub apps: Option<Vec<String>>,
    /// The user agreed to pause Play Protect's USB checks while apps are installed.
    pub pause_play_protect: bool,
    /// The user's answer: replace the data of apps already on the phone? None: nobody could
    /// be asked (no terminal, or `--json`, without `--yes`).
    pub confirm_app_data: Option<bool>,
    /// The user's answer: restart the phone's screen (Android framework) for device IDs? None:
    /// nobody could be asked.
    pub confirm_device_id: Option<bool>,
    /// The user's answer: put the phone's own contacts into the account that new contacts go to
    /// (Android 16+)? That uploads them. None: nobody was asked.
    pub contacts_to_google: Option<bool>,
    /// How long the framework may take to come back after a device ID restore.
    pub framework_timeout: Duration,
    /// How long the phone settles before a device ID restore stops its framework, so the
    /// installs and grants just made are on disk (`framework::SETTLE_BEFORE_STOP`).
    pub framework_settle: Duration,
    /// How long the phone may take to finish an install before the user is told to look at
    /// it (`apps::INSTALL_NOTICE_AFTER`).
    pub install_notice_after: Duration,
    /// How long Android may take to save the Wi-Fi networks before a device ID restore stops
    /// it (`wifi::SAVE_TIMEOUT`).
    pub wifi_save_timeout: Duration,
    /// Set by the face to stop: between two files, after the app being installed.
    pub stop: StopFlag,
    /// Folders of shared storage to leave out: `DCIM`, or `Android/media/<app>`.
    pub skip_folders: Vec<String>,
    /// Phones (serials) that do not say whether they are locked, as a wait before the job found
    /// out (`wait_for_phones`): they go by their storage at once.
    pub lock_unclear: Vec<String>,
    /// From the backup of an iPhone: also the photos of its Hidden album.
    pub hidden_photos: bool,
}

impl<'a> RestoreJob<'a> {
    pub fn new(device: &'a dyn Device, backup: PathBuf) -> Self {
        RestoreJob {
            device,
            backup,
            password: None,
            only: None,
            conflict: Conflict::KeepPhone,
            reconnect_timeout: RECONNECT_TIMEOUT,
            space_reserve: RESTORE_RESERVE_BYTES,
            journal: Journal::in_state_dir(),
            apps: None,
            pause_play_protect: false,
            confirm_app_data: None,
            confirm_device_id: None,
            contacts_to_google: None,
            framework_timeout: crate::device::framework::FRAMEWORK_TIMEOUT,
            framework_settle: crate::device::framework::SETTLE_BEFORE_STOP,
            install_notice_after: crate::category::apps::INSTALL_NOTICE_AFTER,
            wifi_save_timeout: crate::category::wifi::SAVE_TIMEOUT,
            stop: StopFlag::default(),
            skip_folders: Vec::new(),
            lock_unclear: Vec::new(),
            hidden_photos: false,
        }
    }
}

impl RestoreJob<'_> {
    /// The user agreed to replace the data of apps already on the phone.
    pub fn replaces_app_data(&self) -> bool {
        self.confirm_app_data == Some(true)
    }

    /// The user agreed to restart the phone's screen for device IDs.
    pub fn restarts_for_device_ids(&self) -> bool {
        self.confirm_device_id == Some(true)
    }

    /// An item of app data or device IDs that has no yes. When `--only` names its category
    /// and nobody could be asked, it fails, so that a script sees that it is missing (as
    /// contacts); after a person's own no, or when it was not named, it is skipped.
    pub(in crate::engine) fn without_a_yes(
        &self,
        run: &mut JobRun,
        item: &str,
        category: CategoryId,
        answer: Option<bool>,
    ) {
        let why = "needs confirmation (--yes)";
        let named = self.only.as_ref().is_some_and(|o| o.contains(&category));
        if answer.is_none() && named {
            run.fail(item, category, &Error::Phone(why.into()));
        } else {
            run.skipped(item, category, why.into());
        }
    }
}

/// The steps of a restore, in their order. `src` gives the parts: a backup, or in
/// a transfer the old phone. `backup_id` names the restore log of earlier runs.
pub(in crate::engine) fn restore_steps(
    run: &mut JobRun,
    src: &dyn Parts,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
    folders: &Folders,
    backup_id: String,
) {
    // Apps first: permissions and app data need them, and their size decides how much room
    // photos and files have. Device IDs last: they restart the Android framework.
    // An older app that stays on the phone because its update failed may be someone else's.
    let mut failed_installs: BTreeSet<String> = BTreeSet::new();
    if let Some(mut installed) = apps::installed_apps(run, plan) {
        // A phone that refuses permissions and settings over USB is told about once.
        let mut usb_hint = false;
        failed_installs = apps::restore_apps(run, src, job, plan, &mut installed, &mut usb_hint);
        let given = (&installed, &failed_installs);
        permissions::restore_permissions(run, plan, given, &mut usb_hint, src.source());
        app_data::restore_app_data(run, src, job, plan, &installed);
    }
    // App media after the apps, so that the app is there when its files come.
    if !folders.is_empty() {
        // Installs and app data took room since the phone was looked at.
        let apps_took_room =
            plan.installs() > 0 || (plan.data_apps() > 0 && job.replaces_app_data());
        let media_warnings = apps::media_warnings(run, plan, &failed_installs, src.source());
        folders.restore(run, src, job, apps_took_room, &media_warnings, backup_id);
    }
    phone_data::restore_phone_data(run, src, job, plan);
    wifi::restore_wifi(run, src, job, plan);
    device_id::restore_device_ids(run, src, job, plan, &failed_installs);
}

pub fn run_restore(job: RestoreJob<'_>, sink: &mut dyn EventSink) -> Result<Report> {
    let dev = job.device;
    let info = dev.info().clone();
    let mut run = JobRun::new("restore", dev, &mut *sink, job.reconnect_timeout)
        .with_stop(job.stop.clone())
        .going_by_storage(&job.lock_unclear);
    let _phone = job.journal.lock_phone_for_job(&info.serial)?;
    run.recover(&job.journal)?;
    let backup = AnyBackup::open(
        &job.backup,
        job.password.as_ref(),
        job.hidden_photos,
        &job.journal,
        &job.stop,
    )?;
    let manifest = backup.manifest()?;
    let mut plan = plan_restore(
        &info,
        &manifest,
        backup.encrypted(),
        job.only.as_deref(),
        job.apps.as_deref(),
    )?;
    plan.leave_out(&manifest, &job.skip_folders)?;
    let mut left_out = plan.skipped.clone();
    left_out.extend(plan.rejected.iter().cloned());
    let incomplete = backup.incomplete()?;
    if let Some(sentence) = incomplete.sentence() {
        run.notice(sentence);
    }
    let only = job.only.as_ref();
    if only.is_none_or(|only| only.contains(&CategoryId::AppMedia)) {
        for note in manifest.notes() {
            run.notice(note.into());
        }
    }
    for note in backup.photo_notes_for(job.only.as_deref()) {
        run.notice(note);
    }
    if let Some(files) = backup.sms_backup() {
        let again = CategoryId::PHONE_DATA.into_iter();
        let again = again.filter(|c| plan.phone_data.contains_key(c));
        for note in again.filter_map(|c| files.again(c)) {
            run.notice(note);
        }
    }
    if plan.phone_data.contains_key(&CategoryId::Messages) {
        if let Some(words) = backup.before_messages() {
            run.notice(words.into());
        }
    }
    // What this restore would have done, had the backup held it.
    let planned: Vec<String> = plan.items().into_iter().map(|(item, _)| item).collect();
    let picked_app = |item: &str| {
        let package = item.split_once(':').map_or("", |(_, p)| p);
        job.apps
            .as_ref()
            .is_none_or(|apps| apps.iter().any(|a| a == package))
    };
    left_out.extend(
        incomplete
            .missing
            .iter()
            .filter(|i| plan.wants(i.category) && !planned.contains(&i.item))
            .filter(|i| !i.category.per_app() || picked_app(&i.item))
            .map(Incomplete::as_skipped),
    );
    if plan.wants(CategoryId::AppMedia) {
        for app in job.apps.iter().flatten() {
            let item = CategoryId::AppMedia.item(app);
            if !planned.contains(&item) && !left_out.iter().any(|i| i.item == item) {
                left_out.push(ItemReport {
                    item,
                    category: CategoryId::AppMedia,
                    outcome: Outcome::Skipped {
                        reason: "this app has no media in this backup".into(),
                    },
                    warnings: Vec::new(),
                });
            }
        }
    }
    // What the user did not agree to is skipped, so it needs no root.
    let agreed = |c: &CategoryId| match c {
        CategoryId::AppData => job.replaces_app_data(),
        CategoryId::DeviceId => job.restarts_for_device_ids(),
        _ => true,
    };
    run.works_on(plan.items().into_iter().map(|(_, c)| c).filter(agreed));
    run.wait_for_ready_phone(plan.root_helps)?;
    if plan.is_empty() {
        return Err(nothing_to_do("restore", &left_out));
    }
    for (series, category) in &plan.unknown {
        left_out.push(ItemReport {
            item: series.clone(),
            category: *category,
            outcome: Outcome::Skipped {
                reason: "made by a newer phonehop; update phonehop to restore it".into(),
            },
            warnings: Vec::new(),
        });
    }
    let backup_id = backup.id(&manifest);
    let folders = run.retry("", || {
        Folders::check(dev, &plan, job.space_reserve, &job.journal, &backup_id)
    })?;
    // Only what goes to the phone: APK files to install, data the user agreed to replace.
    let app_bytes: u64 = plan
        .apps
        .iter()
        .map(|a| {
            let apks = plan.wants(CategoryId::Apps) && plan.app_parts.contains_key(&a.apk_series());
            let data = plan.wants(CategoryId::AppData)
                && agreed(&CategoryId::AppData)
                && plan.app_parts.contains_key(&a.data_series());
            u64::from(apks) * a.apk_bytes + u64::from(data) * a.data_bytes
        })
        .sum();
    let items = plan.items().into_iter().map(|(item, _)| item).collect();
    run.announce(items, folders.bytes() + app_bytes, left_out);
    restore_steps(&mut run, backup.parts(), &job, &plan, &folders, backup_id);

    let report = run.into_report();
    sink.emit(&Event::Finished {
        report: report.clone(),
        backup: None,
        export: None,
    });
    Ok(report)
}
