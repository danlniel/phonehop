//! Jobs: plan → run → events → report. Faces only build jobs and render events.

use std::time::Duration;

mod backup;
mod job_run;
mod restore;
mod selection;

pub use crate::category::shared_storage::Conflict;
pub use crate::model::event::{Event, EventSink};
pub use crate::model::report::{ItemReport, Outcome, Report};
pub use backup::{BackupJob, disk_free, run_backup};
pub use restore::incomplete::Incomplete;
pub use restore::plan::{RestorePlan, plan_restore};
pub use restore::{RestoreJob, run_restore};
pub use selection::select;

pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(120);

#[cfg(test)]
mod tests;
