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
    /// Its report cannot be read: it is damaged.
    pub report_damaged: bool,
    /// The backup of an iPhone that stopped early. It does not say what it lacks.
    pub iphone_unfinished: bool,
    /// Files of another program that may not hold everything, each with what is wrong.
    pub files: Vec<String>,
}

/// How many missing items a sentence names before it counts the rest.
const NAMED: usize = 8;

impl Incomplete {
    /// What the backup's report says. A damaged report says nothing about the parts: the
    /// restore goes on, and says that it cannot tell.
    pub fn of(dir: &BackupDir) -> Result<Incomplete> {
        use std::io::ErrorKind::{InvalidData, NotFound, UnexpectedEof};
        let damaged = Incomplete {
            report_damaged: true,
            ..Incomplete::default()
        };
        match dir.report() {
            Ok(report) => Ok(Incomplete {
                missing: report.not_done().cloned().collect(),
                stopped: report.stopped,
                ..Incomplete::default()
            }),
            Err(Error::Io(e)) if e.kind() == NotFound => Ok(Incomplete {
                interrupted: true,
                ..Incomplete::default()
            }),
            Err(Error::Io(e)) if matches!(e.kind(), InvalidData | UnexpectedEof) => Ok(damaged),
            // The computer could not read it: that is no answer either way.
            Err(Error::Io(e)) => Err(e.into()),
            // Not readable with a password that opened the manifest: damaged too.
            Err(_) => Ok(damaged),
        }
    }

    /// One sentence for the user; None when the backup is complete.
    pub fn sentence(&self) -> Option<String> {
        if self.iphone_unfinished {
            return Some(
                "The iPhone had not finished this backup: it may not hold everything.".into(),
            );
        }
        if !self.files.is_empty() {
            let more = self.files.len().saturating_sub(NAMED);
            let mut list = self.files[..self.files.len() - more].join("; ");
            if more > 0 {
                list.push_str(&format!("; and {more} more"));
            }
            return Some(format!("These files may not hold everything: {list}."));
        }
        if self.report_damaged {
            return Some(
                "This backup's report is damaged, so it cannot say whether the backup finished. Check the backup."
                    .into(),
            );
        }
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
