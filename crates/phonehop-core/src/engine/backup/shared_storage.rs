//! Backs up photos and files, one top-level folder at a time (spec §8.1), and app media, one
//! app at a time.

use crate::Result;
use crate::category::shared_storage::{self, AppMedia, PhoneSkips, TopFolder};
use crate::device::Device;
use crate::engine::backup::BackupRun;
use crate::engine::job_run::megabytes;
use crate::format::SeriesKind;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

pub(in crate::engine) struct FolderPlan {
    /// The folders to back up, with the size the exclude rules leave of them.
    pub folders: Vec<(TopFolder, PhoneSkips)>,
    /// The exclude rules that leave nothing out.
    pub idle_rules: Vec<String>,
    /// The folders that are left out altogether.
    pub excluded: Vec<ItemReport>,
}

/// What to back up of photos and files, and of `app_media`.
pub(in crate::engine) fn plan_folders(
    dev: &dyn Device,
    selected: &[CategoryId],
    app_media: &[TopFolder],
    excludes: &[String],
) -> Result<FolderPlan> {
    let wants_media = selected
        .iter()
        .any(|c| matches!(c, CategoryId::Photos | CategoryId::Files));
    let mut folders: Vec<(TopFolder, PhoneSkips)> = Vec::new();
    let mut idle_rules = excludes.to_vec();
    let mut excluded = Vec::new();
    let mut found = if wants_media {
        shared_storage::list_top_folders(dev)?
    } else {
        Vec::new()
    };
    found.retain(|top| selected.contains(&top.category));
    found.extend(app_media.iter().cloned());
    for mut top in found {
        if shared_storage::excludes_all_below(&top.name, excludes) {
            excluded.push(ItemReport {
                item: top.category.folder_item(&top.name),
                category: top.category,
                outcome: Outcome::Skipped {
                    reason: "left out by the exclude rules".into(),
                },
                warnings: vec![],
            });
            idle_rules.retain(|r| !shared_storage::rule_covers_all_below(r, &top.name));
            continue;
        }
        let (bytes, skips) = shared_storage::plan_excludes(dev, &top, excludes)?;
        top.bytes = bytes;
        idle_rules.retain(|r| !skips.used.contains(r));
        folders.push((top, skips));
    }
    Ok(FolderPlan {
        folders,
        idle_rules,
        excluded,
    })
}

/// What the user asked for of app media and does not get: without an item of its own, nobody
/// would see that it was not copied.
pub(in crate::engine) fn media_left_out(
    only: Option<&[CategoryId]>,
    named: Option<&[String]>,
    media: &AppMedia,
) -> Vec<ItemReport> {
    let c = CategoryId::AppMedia;
    let report = |item: String, outcome| ItemReport {
        item,
        category: c,
        outcome,
        warnings: vec![],
    };
    let skipped = |reason: &str| Outcome::Skipped {
        reason: reason.into(),
    };
    let mut left_out = Vec::new();
    let has = |item: &String| {
        let mut folders = media.folders.iter();
        folders.any(|f| c.folder_item(&f.name) == *item)
    };
    let items = || named.unwrap_or_default().iter().map(|app| c.item(app));
    // What the phone did not show is nothing of the named apps when it showed all of those.
    let all_seen = named.is_some() && items().all(|item| has(&item));
    if let Some(error) = media.gap().filter(|_| !all_seen) {
        left_out.push(report(c.id().into(), Outcome::Failed { error }));
        // Which of the named apps have media is not known either.
        return left_out;
    }
    if only.is_some() && named.is_none() && media.folders.is_empty() {
        let why = skipped("no app keeps files in Android/media on this phone");
        left_out.push(report(c.id().into(), why));
    }
    left_out.extend(
        items()
            .filter(|item| !has(item))
            .map(|item| report(item, skipped("this app keeps no files in Android/media"))),
    );
    left_out
}

pub(super) fn backup_folders(backup: &mut BackupRun, folders: &[(TopFolder, PhoneSkips)]) {
    let dev = backup.run.dev;
    let excludes = &backup.job.excludes;
    for (top, skips) in folders {
        let item = top.category.folder_item(&top.name);
        if backup.run.stopped_before(&item, top.category) {
            continue;
        }
        backup.run.started(&item, top.bytes);
        let series = SeriesKind::of_folder(&top.name).series();
        let written = backup.write_series(&item, &series, top.category, top.bytes, |w, p| {
            shared_storage::backup(dev, top, w, excludes, skips, p)
        });
        match written {
            Ok(stats) => {
                let mut detail = format!("{} files, {}", stats.files, megabytes(stats.bytes));
                if stats.excluded > 0 {
                    detail.push_str(&format!(", {} skipped by exclude rules", stats.excluded));
                }
                backup.run.done(&item, top.category, detail, stats.warnings);
            }
            Err(e) => backup.run.fail(&item, top.category, &e),
        }
    }
}
