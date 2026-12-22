//! Backs up the device ID of each app (spec §8.6).

use crate::category::device_id;
use crate::engine::backup::BackupRun;
use crate::engine::backup::apps::AppBackupPlan;
use crate::model::category::CategoryId;

pub(crate) fn backup_device_ids(backup: &mut BackupRun, plan: &AppBackupPlan) {
    if backup.run.stopped_before("deviceid", CategoryId::DeviceId) {
        return;
    }
    let dev = backup.run.dev;
    let packages: Vec<String> = plan.apps.iter().map(|a| a.package().to_string()).collect();
    backup.run.started("deviceid", 0);
    match backup.write_series("deviceid", "deviceid", CategoryId::DeviceId, 0, |w, _| {
        device_id::backup(dev, &packages, w)
    }) {
        Ok(ids) => {
            let detail = format!("{} app device IDs", ids.len());
            backup
                .run
                .done("deviceid", CategoryId::DeviceId, detail, Vec::new());
        }
        Err(e) => backup.run.fail("deviceid", CategoryId::DeviceId, &e),
    }
}
