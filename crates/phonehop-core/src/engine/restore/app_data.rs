//! Replaces the data of the backup's apps (spec §8.2 step 3): root, confirmed.

use std::collections::BTreeMap;

use crate::category::app_data;
use crate::engine::job_run::{JobRun, megabytes};
use crate::engine::restore::parts::Parts;
use crate::engine::{RestoreJob, RestorePlan};
use crate::journal::Change;
use crate::model::category::CategoryId;
use crate::model::event::StepProgress;
use crate::model::source::Source;

pub(crate) fn restore_app_data(
    run: &mut JobRun,
    src: &dyn Parts,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
    installed: &BTreeMap<String, u64>,
) {
    if !plan.wants(CategoryId::AppData) {
        return;
    }
    let dev = run.dev;
    // Replacing an app's data stops the app; Android then switches off its keyboard and
    // accessibility services. They are put back after the last app.
    let mut kept = app_data::KeptSettings::default();
    if job.confirm_app_data {
        let noted = run.retry("", || app_data::keep_settings(dev, &job.journal, &mut kept));
        if let Err(e) = noted {
            run.notice(format!(
                "the keyboard and accessibility settings could not be noted, so they are not put back if stopping an app changes them: {e}"
            ));
        }
    }
    for rec in plan
        .apps
        .iter()
        .filter(|a| plan.app_parts.contains_key(&a.data_series()))
    {
        let item = CategoryId::AppData.item(&rec.package);
        if run.stopped_before(&item, CategoryId::AppData) {
            continue;
        }
        if !job.confirm_app_data {
            run.skipped(
                &item,
                CategoryId::AppData,
                "needs confirmation (--yes)".into(),
            );
            continue;
        }
        let Some(&have) = installed.get(&rec.package) else {
            run.skipped(
                &item,
                CategoryId::AppData,
                "the app is not installed".into(),
            );
            continue;
        };
        // Android apps cannot read data of a newer version of themselves.
        if have < rec.version_code {
            run.skipped(
                &item,
                CategoryId::AppData,
                format!(
                    "the phone has an older version of this app ({have}) than {} ({}); its data was left as it is",
                    src.source().the(),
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
        let bytes = rec.data_bytes * src.passes();
        run.started(&item, bytes);
        let result = run.with_retry(&item, bytes, |p| {
            let got = src.get(parts, &mut |step| {
                if let StepProgress::Bytes(n) = step {
                    p(n);
                }
            })?;
            let restored = app_data::restore(dev, &job.journal, &rec.package, src.reader(&got), p);
            src.done_with(&got);
            restored
        });
        match result {
            Ok(s) => {
                warnings.extend(src.warnings());
                warnings.extend(s.warnings);
                let detail = format!("{} files, {}", s.files, megabytes(s.bytes));
                run.done(&item, CategoryId::AppData, detail, warnings);
            }
            Err(e) => {
                let half_done = job
                    .journal
                    .pending(&dev.info().serial)
                    .unwrap_or_default()
                    .iter()
                    .any(|e| matches!(&e.change, Change::AppDataRestore { package } if *package == rec.package));
                let warnings = if half_done {
                    let again = match src.source() {
                        Source::Backup => "restore it again",
                        Source::OldPhone => "move it again",
                    };
                    vec![format!(
                        "its data on the phone may be only partly replaced: {again} or clear the app's data"
                    )]
                } else {
                    Vec::new()
                };
                run.fail_with(&item, CategoryId::AppData, &e, warnings);
            }
        }
    }
    if job.confirm_app_data {
        let put = run.retry("", || app_data::put_back(dev, &job.journal, &kept));
        if let Err(e) = put {
            run.notice(format!(
                "the keyboard and accessibility settings could not be put back: {e}; the next phonehop run does it"
            ));
        }
    }
}
