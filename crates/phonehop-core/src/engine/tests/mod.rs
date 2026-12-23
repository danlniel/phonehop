//! Whole jobs on the fake phone.

mod backup;
mod disk_full;
mod integrity;
mod interrupted;
mod newer_backup;
mod phone_not_ready;
#[cfg(unix)]
mod private_files;
mod restore_apps;
mod restore_files;
mod restore_plan;
mod resumed_restore;
