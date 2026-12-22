//! Backs up photos and files, one top-level folder at a time (spec §8.1).

use crate::Result;
use crate::category::shared_storage::{self, PhoneSkips, TopFolder};
use crate::device::Device;
use crate::engine::backup::BackupRun;
use crate::engine::job_run::megabytes;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

pub(super) fn item_name(top: &TopFolder) -> String {
    format!("{}:{}", top.category.id(), top.name)
}

/// The folders to back up, with the size the exclude rules leave of them. A folder that is
/// left out altogether goes to `left_out`.
pub(super) fn plan_folders(
    dev: &dyn Device,
    selected: &[CategoryId],
    excludes: &[String],
    left_out: &mut Vec<ItemReport>,
) -> Result<Vec<(TopFolder, PhoneSkips)>> {
    let wants_media = selected
        .iter()
        .any(|c| matches!(c, CategoryId::Photos | CategoryId::Files));
    let mut folders: Vec<(TopFolder, PhoneSkips)> = Vec::new();
    if wants_media {
        for mut top in shared_storage::list_top_folders(dev)? {
            if !selected.contains(&top.category) {
                continue;
            }
            if shared_storage::excludes_all_below(&top.name, excludes) {
                left_out.push(ItemReport {
                    item: item_name(&top),
                    category: top.category,
                    outcome: Outcome::Skipped {
                        reason: "left out by the exclude rules".into(),
                    },
                    warnings: vec![],
                });
                continue;
            }
            let (bytes, skips) = shared_storage::plan_excludes(dev, &top, excludes)?;
            top.bytes = bytes;
            folders.push((top, skips));
        }
    }
    Ok(folders)
}

pub(super) fn backup_folders(backup: &mut BackupRun, folders: &[(TopFolder, PhoneSkips)]) {
    let dev = backup.run.dev;
    let excludes = &backup.job.excludes;
    for (top, skips) in folders {
        let item = item_name(top);
        if backup.run.stopped_before_folder(&item, top.category) {
            continue;
        }
        backup.run.started(&item, top.bytes);
        let series = format!("media/{}", top.name);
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
