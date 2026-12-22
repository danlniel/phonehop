//! What a phone holds, with sizes. Changes nothing on it.

use std::collections::BTreeMap;

use crate::Result;
use crate::category::app_data;
use crate::category::shared_storage::{self, TopFolder};
use crate::device::Device;
use crate::device::packages::{PhoneApp, list_apps};
use crate::model::capability::{CategoryState, backup_states};
use crate::model::category::CategoryId;

pub struct Survey {
    /// What a backup could take. With a password, as that is the default.
    pub states: Vec<CategoryState>,
    /// The user's apps; empty when nothing about apps can be backed up.
    pub apps: Vec<PhoneApp>,
    /// Bytes of data per package; empty without root.
    pub app_data: BTreeMap<String, u64>,
    folders: Vec<TopFolder>,
}

pub fn survey(dev: &dyn Device) -> Result<Survey> {
    let states = backup_states(dev.info(), true);
    let folders = shared_storage::list_top_folders(dev)?;
    let mut survey = Survey {
        states,
        apps: Vec::new(),
        app_data: BTreeMap::new(),
        folders,
    };
    let of_apps = [
        CategoryId::Apps,
        CategoryId::Permissions,
        CategoryId::AppData,
    ];
    if of_apps.into_iter().any(|c| survey.available(c)) {
        survey.apps = list_apps(dev)?;
    }
    if survey.available(CategoryId::AppData) {
        let apps = survey.apps.iter();
        let packages: Vec<String> = apps.map(|a| a.package().to_string()).collect();
        survey.app_data = app_data::sizes(dev, &packages)?;
    }
    Ok(survey)
}

impl Survey {
    fn available(&self, category: CategoryId) -> bool {
        self.states
            .iter()
            .any(|s| s.category == category && s.availability.is_available())
    }

    pub fn apk_bytes(&self) -> u64 {
        self.apps.iter().map(PhoneApp::apk_bytes).sum()
    }

    /// None when phonehop does not know the size before a backup.
    pub fn bytes(&self, category: CategoryId) -> Option<u64> {
        match category {
            CategoryId::Photos | CategoryId::Files => {
                let folders = self.folders.iter().filter(|f| f.category == category);
                Some(folders.map(|f| f.bytes).sum())
            }
            CategoryId::Apps => Some(self.apk_bytes()),
            CategoryId::AppData if self.available(category) => Some(self.app_data.values().sum()),
            _ => None,
        }
    }
}
