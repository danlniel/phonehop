//! Whole jobs on the fake phone.

mod app_media;
mod backup;
mod backup_apps;
mod changed_meanwhile;
mod disk_full;
mod export;
mod installs;
mod integrity;
mod interrupted;
mod iphone;
mod media_scan;
mod move_texts;
mod newer_backup;
mod other_users;
mod permissions;
mod phone_data;
mod phone_not_ready;
#[cfg(unix)]
mod private_files;
mod restore_apps;
mod restore_files;
mod restore_plan;
mod resumed_restore;
mod sms_backup;
mod stopped_apps;
mod stopping;
mod transfer;
mod wifi;
