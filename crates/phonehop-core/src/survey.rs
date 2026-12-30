//! What a phone holds, with sizes. Changes nothing on it.

use std::collections::BTreeMap;

use crate::category::app_data;
use crate::category::phone_data::count::{Counted, count};
use crate::category::shared_storage::{self, TopFolder};
use crate::device::Device;
use crate::device::framework::{LockState, lock_state};
use crate::device::packages::{PhoneApp, list_apps};
use crate::model::capability::{CategoryState, backup_states, not_readable};
use crate::model::category::{APP_MEDIA_DIR, CategoryId};
use crate::{Error, Result};

pub struct Survey {
    /// What a backup could take. With a password, as that is the default.
    pub states: Vec<CategoryState>,
    /// The user's apps; empty when nothing about apps can be backed up.
    pub apps: Vec<PhoneApp>,
    /// Bytes of data per package; empty without root.
    pub app_data: BTreeMap<String, u64>,
    /// Bytes per folder of `Android/media`, most of them named after an app.
    pub app_media: BTreeMap<String, u64>,
    /// How many contacts, calls, events and messages. Without those that the phone did not tell.
    pub counts: BTreeMap<CategoryId, Counted>,
    /// What the phone could not show of `Android/media`: the size leaves it out.
    pub media_gap: Option<String>,
    /// Nobody can read the user's files while it is locked: their sizes are not known.
    pub lock: LockState,
    folders: Vec<TopFolder>,
}

/// Does not wait for a phone that is locked or still starting. The second is an error.
pub fn survey(dev: &dyn Device) -> Result<Survey> {
    let mut states = backup_states(dev.info(), true);
    let lock = lock_state(dev)?;
    let locked = lock == LockState::Locked;
    let mut folders = Vec::new();
    let mut app_media = BTreeMap::new();
    let mut media_gap = None;
    if !locked {
        folders = shared_storage::list_top_folders(dev)?;
        match shared_storage::measure_app_media(dev) {
            Ok(Some(found)) => {
                media_gap = found.gap();
                let folders = found.folders.into_iter();
                let named = folders.map(|f| (name_in_media(&f), f.bytes));
                app_media.extend(named);
            }
            // Also an odd error, of worn-out storage, say: the rest can still be looked at.
            Ok(None) | Err(Error::Command { .. }) => {
                not_readable(&mut states, CategoryId::AppMedia);
            }
            Err(e) => return Err(e),
        }
    }
    let mut survey = Survey {
        states,
        apps: Vec::new(),
        app_data: BTreeMap::new(),
        app_media,
        counts: BTreeMap::new(),
        media_gap,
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
    for kind in CategoryId::PHONE_DATA {
        if survey.available(kind) && !locked {
            if let Some(n) = count(dev, kind)? {
                survey.counts.insert(kind, n);
            }
        }
    }
    Ok(survey)
}

fn name_in_media(folder: &TopFolder) -> String {
    let name = folder.name.strip_prefix(APP_MEDIA_DIR).unwrap_or_default();
    name.trim_start_matches('/').to_string()
}

impl Survey {
    fn available(&self, category: CategoryId) -> bool {
        self.states
            .iter()
            .any(|s| s.category == category && s.availability.is_available())
    }

    /// The folders at the top of the shared storage: name, category and size.
    pub fn top_folders(&self) -> impl Iterator<Item = (&str, CategoryId, u64)> {
        self.folders
            .iter()
            .map(|f| (f.name.as_str(), f.category, f.bytes))
    }

    pub fn apk_bytes(&self) -> u64 {
        self.apps.iter().map(PhoneApp::apk_bytes).sum()
    }

    /// None when phonehop does not know the size before a backup.
    pub fn bytes(&self, category: CategoryId) -> Option<u64> {
        match category {
            CategoryId::Photos | CategoryId::Files | CategoryId::AppMedia | CategoryId::AppData
                if self.lock == LockState::Locked =>
            {
                None
            }
            CategoryId::Photos | CategoryId::Files => {
                let folders = self.folders.iter().filter(|f| f.category == category);
                Some(folders.map(|f| f.bytes).sum())
            }
            CategoryId::AppMedia if self.available(category) => Some(self.app_media.values().sum()),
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
    use crate::model::capability::Reason;
    use crate::model::phone::RootMode;
    use crate::test_support::{people_phone, without_android};

    fn phone() -> FakeDevice {
        let dev = FakeDevice::android(34).with_root(RootMode::Su);
        dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), &[1; 4096], 1);
        dev.install_app(FakeApp::new("com.example.chat", 7));
        dev.put_file("/data/data/com.example.chat/files/x", &[1; 4096], 1);
        dev
    }

    #[test]
    fn a_locked_phone_has_no_sizes_instead_of_zeros() {
        let user = [
            CategoryId::Photos,
            CategoryId::Files,
            CategoryId::AppMedia,
            CategoryId::AppData,
        ];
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

    /// Without the helper: a look at a phone leaves nothing on it.
    #[test]
    fn contacts_messages_calls_and_events_are_counted() {
        let dev = people_phone();
        let found = survey(&dev).unwrap();
        let of = |c| found.counts.get(&c).map(|n| (n.own, n.in_accounts));
        assert_eq!(of(CategoryId::Contacts), Some((2, 1)));
        assert_eq!(of(CategoryId::Messages), Some((4, 0)));
        assert_eq!(found.counts.len(), 4);
        assert!(!dev.log().iter().any(|l| l.contains("helper")));
        dev.lock();
        assert!(survey(&dev).unwrap().counts.is_empty(), "nobody can see");

        let old = FakeDevice::android(29);
        old.set_phone_data(people_phone().phone_data());
        let found = survey(&old).unwrap();
        assert!(!found.counts.contains_key(&CategoryId::Calls));
        assert_eq!(found.counts.len(), 3);
    }

    #[test]
    fn app_media_has_sizes_per_app() {
        let dev = phone();
        let media = format!("{STORAGE_ROOT}/Android/media");
        dev.put_file(&format!("{media}/com.example.chat/a.jpg"), &[1; 100], 1);
        dev.put_file(&format!("{media}/com.maker.gallery/b.jpg"), &[1; 23], 1);
        let found = survey(&dev).unwrap();
        // As the phone's `du` counts: whole kilobytes.
        assert_eq!(found.bytes(CategoryId::AppMedia), Some(2048));
        let sizes: Vec<_> = found.app_media.iter().collect();
        assert_eq!(
            sizes,
            [
                (&"com.example.chat".to_string(), &1024),
                (&"com.maker.gallery".to_string(), &1024)
            ]
        );
        let says = format!("find: {media}: Permission denied");
        dev.fail_next(&format!("find {media} -mindepth"), 1, &says);
        let refused = survey(&dev).unwrap();
        assert_eq!(refused.bytes(CategoryId::AppMedia), None);
        let state = refused.states.iter();
        let state = state.filter(|s| s.category == CategoryId::AppMedia);
        let reasons: Vec<_> = state.map(|s| s.availability.reason()).collect();
        assert_eq!(reasons, [Some(Reason::NotReadable)]);
    }

    #[test]
    fn a_phone_without_the_android_folder_has_no_app_media() {
        for sdk in [28, 34] {
            let dev = FakeDevice::android(sdk);
            dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), &[1; 4096], 1);
            let found = survey(&without_android(dev)).unwrap();
            assert_eq!(found.bytes(CategoryId::Photos), Some(4096), "{sdk}");
            assert_eq!(found.bytes(CategoryId::AppMedia), Some(0), "{sdk}");
            assert!(found.available(CategoryId::AppMedia), "{sdk}");
        }
    }

    /// Without a word, the size of app media would look like all of it.
    #[test]
    fn a_folder_that_the_phone_cannot_show_is_named() {
        let dev = phone();
        let media = format!("{STORAGE_ROOT}/Android/media");
        dev.put_file(&format!("{media}/com.example.chat/a.jpg"), &[1; 100], 1);
        assert_eq!(survey(&dev).unwrap().media_gap, None);
        let says = format!("find: {media}/com.odd: Permission denied\n");
        let names = format!("{media}/com.example.chat\0");
        dev.answer_next(&format!("find {media} -mindepth"), 1, &names, &says);
        let found = survey(&dev).unwrap();
        assert_eq!(found.bytes(CategoryId::AppMedia), Some(1024));
        assert!(
            found
                .media_gap
                .unwrap()
                .contains("com.odd: Permission denied")
        );
    }

    /// A chat app can have 100,000 files there, and `check` has to be quick.
    #[test]
    fn app_media_is_measured_with_one_du_and_no_file_is_listed() {
        let dev = FakeDevice::android(34);
        let media = format!("{STORAGE_ROOT}/Android/media");
        for app in ["com.example.chat", "com.maker.gallery"] {
            for n in 0..5 {
                dev.put_file(&format!("{media}/{app}/{n}.jpg"), b"x", 1);
            }
        }
        survey(&dev).unwrap();
        let log = dev.log();
        let of_media: Vec<&String> = log.iter().filter(|c| c.contains("Android")).collect();
        assert_eq!(
            of_media,
            [
                &format!(
                    "find {STORAGE_ROOT}/Android -mindepth 1 -maxdepth 1 -print0; echo @end $?"
                ),
                &format!("find {media} -mindepth 1 -maxdepth 1 -print0; echo @end $?"),
                &format!("du -s -k {media}/com.example.chat {media}/com.maker.gallery"),
            ]
        );
        assert!(log.iter().all(|c| !c.contains("-type f")), "{log:?}");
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
