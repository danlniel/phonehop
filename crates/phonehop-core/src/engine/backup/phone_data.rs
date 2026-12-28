//! Backs up contacts, call history, calendar and messages (spec §9). First of all: they are
//! small, and nobody wants to lose them to a cable that is pulled during the photos.

use std::collections::BTreeMap;

use crate::Result;
use crate::category::phone_data::count::count;
use crate::category::phone_data::{self, Copied, helper::Helper};
use crate::device::{Device, helper_process};
use crate::engine::backup::BackupRun;
use crate::engine::job_run::JobRun;
use crate::model::category::CategoryId;
use crate::model::event::StepProgress;

/// How many of each kind the phone has, for the progress. Without those it did not tell.
pub(in crate::engine) fn expected(
    dev: &dyn Device,
    selected: &[CategoryId],
) -> Result<BTreeMap<CategoryId, u64>> {
    let mut all = BTreeMap::new();
    for kind in CategoryId::PHONE_DATA {
        if !selected.contains(&kind) {
            continue;
        }
        if let Some(c) = count(dev, kind)? {
            all.insert(kind, c.own + c.in_accounts);
        }
    }
    Ok(all)
}

/// Returns what of each is in the backup.
pub(crate) fn backup_phone_data(
    backup: &mut BackupRun,
    selected: &[CategoryId],
    expected: &BTreeMap<CategoryId, u64>,
) -> BTreeMap<CategoryId, Copied> {
    let mut copied = BTreeMap::new();
    let job = backup.job; // not a borrow of `backup`
    let helper = Helper::new(backup.run.dev, &job.journal);
    for kind in CategoryId::PHONE_DATA {
        let item = kind.id();
        if !selected.contains(&kind) || backup.run.stopped_before(item, kind) {
            continue;
        }
        backup.run.started(item, 0);
        let total = expected.get(&kind).copied().unwrap_or(0);
        let result = backup.write_series_steps(item, item, kind, 0, |w, step| {
            phone_data::backup(kind, &helper, w, &mut |done| {
                let total = total.max(done);
                step(StepProgress::Count { done, total });
            })
        });
        match result {
            Ok(c) => {
                let mut detail = kind.entries(c.count);
                if c.in_accounts > 0 {
                    detail.push_str(&format!(", {} of them of an account", c.in_accounts));
                }
                backup.run.done(item, kind, detail, c.warnings.clone());
                copied.insert(kind, c);
            }
            Err(e) => backup.run.fail(item, kind, &e),
        }
    }
    clean_up(&mut backup.run, &helper);
    copied
}

/// Takes the helper and its permissions away from its phone, but not before it has ended: after
/// a lost phone it may still write, and the next run waits only for what the journal names. What
/// fails is in the journal for the next run.
pub(in crate::engine) fn clean_up(run: &mut JobRun, helper: &Helper) {
    let phone = match run.peer {
        None => "phone",
        Some(peer) if std::ptr::addr_eq(peer, helper.dev()) => "old phone",
        Some(_) => "new phone",
    };
    let limit = run.helper_limit();
    let mut ended = None;
    let cleaned = run.with_retry_steps("", 0, |step| {
        if helper.has_open()? {
            let mut waiting = |why| step(StepProgress::Waiting(why));
            ended = helper_process::wait_for_end(helper.dev(), phone, limit, &mut waiting)?
                .or(ended.take());
        }
        helper.clean_up()
    });
    if let Some(said) = ended {
        run.notice(said);
    }
    if let Err(e) = cleaned {
        run.notice(format!(
            "phonehop's temporary file or permission is still on the {phone} ({e}); the next phonehop run takes it away"
        ));
    }
}
