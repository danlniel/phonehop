//! What a phone holds, with sizes. Changes nothing on it.

use std::collections::BTreeMap;

use crate::Result;
use crate::category::app_data;
use crate::category::shared_storage::{self, TopFolder};
use crate::device::Device;
use crate::device::framework::{LockState, lock_state};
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
    /// Nobody can read the user's files while it is locked: their sizes are not known.
    pub lock: LockState,
    folders: Vec<TopFolder>,
}

/// Does not wait for a phone that is locked or still starting. The second is an error.
pub fn survey(dev: &dyn Device) -> Result<Survey> {
    let states = backup_states(dev.info(), true);
    let lock = lock_state(dev)?;
    let locked = lock == LockState::Locked;
    let folders = if locked {
        Vec::new()
    } else {
        shared_storage::list_top_folders(dev)?
    };
    let mut survey = Survey {
        states,
        apps: Vec::new(),
        app_data: BTreeMap::new(),
        lock,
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
    if survey.available(CategoryId::AppData) && !locked {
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
            CategoryId::Photos | CategoryId::Files | CategoryId::AppData
                if self.lock == LockState::Locked =>
            {
                None
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::device::STORAGE_ROOT;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::model::phone::RootMode;

    fn phone() -> FakeDevice {
        let dev = FakeDevice::android(34).with_root(RootMode::Su);
        dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), &[1; 4096], 1);
        dev.install_app(FakeApp::new("com.example.chat", 7));
        dev.put_file("/data/data/com.example.chat/files/x", &[1; 4096], 1);
        dev
    }

    #[test]
    fn a_locked_phone_has_no_sizes_instead_of_zeros() {
        let user = [CategoryId::Photos, CategoryId::Files, CategoryId::AppData];
        let dev = phone();
        let open = survey(&dev).unwrap();
        assert!(open.lock == LockState::Unlocked && user.iter().all(|c| open.bytes(*c).is_some()));
        assert!(open.bytes(CategoryId::Photos).unwrap() > 0);
        dev.lock();
        let locked = survey(&dev).unwrap();
        assert!(locked.lock == LockState::Locked && locked.app_data.is_empty());
        for c in user {
            assert_eq!(locked.bytes(c), None, "{c:?}");
        }
        assert_eq!(locked.apps.len(), 1, "apps can still be listed");
    }

    #[test]
    fn a_phone_that_is_still_starting_cannot_be_looked_at() {
        let dev = phone();
        dev.is_starting(5);
        assert!(matches!(survey(&dev), Err(Error::PhoneNotReady(_))));
    }

    /// It goes by the storage at once: `check` does not wait.
    #[test]
    fn an_unknown_lock_state_is_read_from_the_storage() {
        for (locked, want) in [(false, LockState::Unclear), (true, LockState::Locked)] {
            let dev = phone();
            dev.is_unclear_about_its_user(u32::MAX, 0, "RUNNING_MAKERS_WAY\n", "");
            if locked {
                dev.lock();
            }
            let found = survey(&dev).unwrap();
            assert_eq!(found.lock, want);
            assert_eq!(found.bytes(CategoryId::Photos).is_none(), locked);
        }
    }
}
