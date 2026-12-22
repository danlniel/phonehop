//! Backs up the Wi-Fi networks (spec §8.6).

use crate::category::wifi;
use crate::engine::backup::BackupRun;
use crate::model::category::CategoryId;

pub(crate) fn backup_wifi(backup: &mut BackupRun) {
    if backup.run.stopped_before("wifi", CategoryId::Wifi) {
        return;
    }
    let dev = backup.run.dev;
    backup.run.started("wifi", 0);
    match backup.write_series("wifi", "wifi", CategoryId::Wifi, 0, |w, _| {
        wifi::backup(dev, w)
    }) {
        Ok(b) => {
            let warnings = b
                .skipped
                .iter()
                .map(|s| format!("not backed up: {s}"))
                .collect();
            let detail = format!("{} networks", b.networks.len());
            backup.run.done("wifi", CategoryId::Wifi, detail, warnings);
        }
        Err(e) => backup.run.fail("wifi", CategoryId::Wifi, &e),
    }
}
