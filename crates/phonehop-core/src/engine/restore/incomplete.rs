//! What a backup lacks: it stopped early, or items failed when it was made. A restore says
//! so, so that nobody wipes the old phone believing everything is on the new one.

use crate::format::BackupDir;
use crate::model::report::{ItemReport, Outcome};
use crate::{Error, Result};

/// What a backup does not hold of what was chosen when it was made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Incomplete {
    /// It has no report: it was interrupted, and anything may be missing.
    pub interrupted: bool,
    /// Why it stopped early.
    pub stopped: Option<String>,
    /// The chosen items it does not hold.
    pub missing: Vec<ItemReport>,
}

/// How many missing items a sentence names before it counts the rest.
const NAMED: usize = 8;

impl Incomplete {
    /// What the backup's report says. A report that cannot be read says nothing here:
    /// checking the backup tells why.
    pub fn of(dir: &BackupDir) -> Result<Incomplete> {
        match dir.report() {
            Ok(report) => Ok(Incomplete {
                interrupted: false,
                missing: report.not_done().cloned().collect(),
                stopped: report.stopped,
            }),
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(Incomplete {
                interrupted: true,
                ..Incomplete::default()
            }),
            Err(Error::Io(e)) => Err(e.into()),
            // Damaged, or not readable with this password: verify says which.
            Err(_) => Ok(Incomplete::default()),
        }
    }

    /// One sentence for the user; None when the backup is complete.
    pub fn sentence(&self) -> Option<String> {
        if self.interrupted {
            return Some(
                "This backup was interrupted before it finished (it has no report): it may not hold everything that was chosen."
                    .into(),
            );
        }
        if self.missing.is_empty() {
            return self
                .stopped
                .as_ref()
                .map(|_| "This backup stopped before it finished.".into());
        }
        let how = if self.stopped.is_some() {
            "it stopped before it finished"
        } else {
            "some items failed when it was made"
        };
        let mut names: Vec<&str> = self.missing.iter().map(|i| i.item.as_str()).collect();
        let more = names.len().saturating_sub(NAMED);
        names.truncate(NAMED);
        let mut list = names.join(", ");
        if more > 0 {
            list.push_str(&format!(" and {more} more"));
        }
        Some(format!(
            "This backup is incomplete: {how}. Not in it: {list}."
        ))
    }

    /// A missing item as a restore reports it: skipped, and why.
    pub fn as_skipped(item: &ItemReport) -> ItemReport {
        let reason = match item.outcome {
            Outcome::Failed { .. } => "not in this backup: it failed when the backup was made",
            _ => "not in this backup: the backup stopped before it",
        };
        ItemReport {
            item: item.item.clone(),
            category: item.category,
            outcome: Outcome::Skipped {
                reason: reason.into(),
            },
            warnings: Vec::new(),
        }
    }
}
