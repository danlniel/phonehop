//! Which categories a job works on, and why the others are left out.

use crate::Error;
use crate::model::capability::{Availability, CategoryState, Reason};
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

/// Requested categories split into runnable ones and skipped items (with reasons).
/// `only = None` means every category that is not "coming later" and not missing from the backup.
pub fn select(
    states: &[CategoryState],
    only: Option<&[CategoryId]>,
) -> (Vec<CategoryId>, Vec<ItemReport>) {
    let requested: Vec<CategoryId> = match only {
        Some(v) => v.to_vec(),
        None => states
            .iter()
            .filter(|s| {
                !matches!(
                    s.availability,
                    Availability::Locked(Reason::NotYetSupported) | Availability::NotInBackup(_)
                )
            })
            .filter(|s| s.category.default_selected())
            .map(|s| s.category)
            .collect(),
    };
    let mut selected = Vec::new();
    let mut skipped = Vec::new();
    for c in requested {
        let a = states
            .iter()
            .find(|s| s.category == c)
            .map(|s| s.availability)
            .unwrap_or(Availability::Available);
        match a.reason() {
            None => selected.push(c),
            Some(r) => skipped.push(ItemReport {
                item: c.id().into(),
                category: c,
                outcome: Outcome::Skipped {
                    reason: r.message().into(),
                },
                warnings: vec![],
            }),
        }
    }
    (selected, skipped)
}

pub(crate) fn nothing_to_do(verb: &str, skipped: &[ItemReport]) -> Error {
    let why: Vec<String> = skipped
        .iter()
        .map(|i| match &i.outcome {
            Outcome::Skipped { reason } => format!("{}: {reason}", i.item),
            Outcome::Failed { error } => format!("{}: {error}", i.item),
            Outcome::Done { .. } => i.item.clone(),
        })
        .collect();
    Error::Usage(format!("Nothing to {verb}. {}", why.join("; ")))
}
