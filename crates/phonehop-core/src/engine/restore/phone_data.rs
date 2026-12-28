//! Puts contacts, call history, calendar and messages on the phone: only what it does not have
//! yet (spec §9).

use crate::Error;
use crate::category::phone_data::count::contacts_go_to_an_account;
use crate::category::phone_data::{self, Restored, helper::Helper};
use crate::engine::backup::clean_up;
use crate::engine::job_run::JobRun;
use crate::engine::restore::parts::Parts;
use crate::engine::{RestoreJob, RestorePlan};
use crate::model::category::CategoryId;
use crate::model::event::StepProgress;
use crate::model::report::{ItemReport, Outcome};
use crate::model::source::Source;

/// Why contacts are not written: the phone would upload them.
fn ask_first(source: Source) -> String {
    let (phone, job) = match source {
        Source::Backup => ("this phone", "restore"),
        Source::OldPhone => ("the new phone", "move"),
    };
    format!(
        "new contacts on {phone} go to an account, such as Google, and phonehop does not upload yours without asking. Say yes when phonehop asks (or use --contacts-to-google), or choose \"Device\" for new contacts in the Contacts app, then {job} the contacts again"
    )
}

pub(crate) fn restore_phone_data(
    run: &mut JobRun,
    src: &dyn Parts,
    job: &RestoreJob<'_>,
    plan: &RestorePlan,
) {
    if plan.phone_data.is_empty() {
        return;
    }
    let dev = run.dev;
    let helper = Helper::new(dev, &job.journal).stops_on(job.stop.clone());
    let mut messages = 0;
    for kind in CategoryId::PHONE_DATA {
        let Some(planned) = plan.phone_data.get(&kind) else {
            continue;
        };
        let item = kind.id();
        if run.stopped_before(item, kind) {
            continue;
        }
        run.started(item, 0);
        if kind == CategoryId::Contacts && job.contacts_to_google != Some(true) {
            match run.retry(item, || contacts_go_to_an_account(dev)) {
                Ok(false) => {}
                // Named by somebody who was not asked: a script must see that they are missing.
                // After a no they are skipped, as that person wanted.
                Ok(true)
                    if job.contacts_to_google.is_none()
                        && job.only.as_ref().is_some_and(|o| o.contains(&kind)) =>
                {
                    run.fail(item, kind, &Error::Phone(ask_first(src.source())));
                    continue;
                }
                Ok(true) => {
                    run.skipped(item, kind, ask_first(src.source()));
                    continue;
                }
                Err(e) => {
                    run.fail(item, kind, &e);
                    continue;
                }
            }
        }
        if kind == CategoryId::Messages {
            if let Some(slow) = plan.slow_messages() {
                run.notice(slow);
            }
        }
        let total = plan.counts.get(&kind).copied().unwrap_or(0);
        let mut tries = 0;
        let result = run
            .with_retry_steps(item, 0, |step| src.get(planned, step))
            .and_then(|got| {
                let restored = run.with_retry_steps(item, 0, |step| {
                    tries += 1;
                    let to_google = job.contacts_to_google == Some(true);
                    phone_data::restore(kind, &helper, &src.reader(&got), to_google, &mut |done| {
                        let total = total.max(done);
                        step(StepProgress::Count { done, total });
                    })
                });
                src.done_with(&got);
                restored
            });
        match result {
            Ok(r) => {
                if kind == CategoryId::Messages {
                    messages = r.added;
                }
                let mut warnings = src.warnings();
                if tries > 1 && r.already > 0 {
                    warnings.push("the phone was lost in between, so some of those \"already on the phone\" are from this run".into());
                }
                run.finish(report(kind, r, warnings));
            }
            Err(e) => run.fail(item, kind, &e),
        }
    }
    clean_up(run, &helper);
    if messages > 0 {
        run.notice("Open your messaging app. If the old messages do not show yet, close it and open it again.".into());
    }
}

fn report(kind: CategoryId, r: Restored, mut warnings: Vec<String>) -> ItemReport {
    let mut detail = format!("{} added", kind.entries(r.added));
    if r.already > 0 {
        detail.push_str(&format!(", {} already on the phone", r.already));
    }
    match r.in_accounts {
        0 => {}
        1 => detail.push_str("; 1 of an account comes back when you sign in to it"),
        n => detail.push_str(&format!(
            "; {n} of an account come back when you sign in to it"
        )),
    }
    warnings.extend(r.notes);
    let outcome = match r.failed {
        0 => Outcome::Done { detail },
        n => {
            let why = match r.why.is_empty() {
                true => ", and Android does not say why".into(),
                false => format!(" ({})", r.why.join("; ")),
            };
            let entries = kind.entries(n);
            Outcome::Failed {
                error: format!("{entries} could not be added{why}; {detail}"),
            }
        }
    };
    ItemReport {
        item: kind.id().into(),
        category: kind,
        outcome,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_named_only_when_there_is_one() {
        let error = |why: &[&str]| {
            let r = Restored {
                added: 1,
                failed: 3,
                why: why.iter().map(|w| w.to_string()).collect(),
                ..Restored::default()
            };
            match report(CategoryId::Messages, r, Vec::new()).outcome {
                Outcome::Failed { error } => error,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            error(&["refused", "too large"]),
            "3 messages could not be added (refused; too large); 1 message added"
        );
        assert_eq!(
            error(&[]),
            "3 messages could not be added, and Android does not say why; 1 message added"
        );
    }
}
