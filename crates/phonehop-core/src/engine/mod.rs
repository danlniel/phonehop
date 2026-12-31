//! Jobs: plan → run → events → report. Faces only build jobs and render events.

use std::time::Duration;

mod any_backup;
mod backup;
mod export;
mod iphone_source;
mod job_run;
mod restore;
mod selection;
mod sms_backup_source;
mod temp_parts;
mod ticker;
mod transfer;

pub use crate::category::phone_data::count::{Counted, contacts_go_to_an_account};
pub use crate::category::shared_storage::{Conflict, exact_rule};
pub use crate::model::event::{Event, EventSink};
pub use crate::model::report::{ItemReport, Outcome, Report};
pub use any_backup::{AnyBackup, Look, describe, describe_files, look};
pub use backup::{BackupJob, disk_free, run_backup};
pub use export::{
    EXPORT_RESERVE_BYTES, ExportJob, ExportKind, ExportOffer, offer_export, run_export,
};
pub use restore::incomplete::Incomplete;
pub use restore::plan::{RestorePlan, plan_restore};
pub use restore::{RestoreJob, run_restore};
pub use selection::select;
pub use sms_backup_source::SmsBackupSource;
pub use transfer::{
    STAGING_RESERVE_BYTES, TransferJob, TransferPlan, plan_transfer, run_transfer,
    run_transfer_with_copy, wait_for_phones,
};

pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(120);

#[cfg(test)]
mod tests;
