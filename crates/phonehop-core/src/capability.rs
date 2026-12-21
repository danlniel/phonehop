//! What can be backed up or restored, and why not. Computed once here; every face renders it.

use serde::{Deserialize, Serialize};

use crate::device::DeviceInfo;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CategoryId {
    Photos,
    Files,
    Apps,
    Permissions,
    AppData,
    Contacts,
    Messages,
    Calls,
    Calendar,
    Wifi,
    DeviceId,
}

impl CategoryId {
    pub const ALL: [CategoryId; 11] = [
        CategoryId::Photos,
        CategoryId::Files,
        CategoryId::Apps,
        CategoryId::Permissions,
        CategoryId::AppData,
        CategoryId::Contacts,
        CategoryId::Messages,
        CategoryId::Calls,
        CategoryId::Calendar,
        CategoryId::Wifi,
        CategoryId::DeviceId,
    ];

    pub fn id(self) -> &'static str {
        match self {
            CategoryId::Photos => "photos",
            CategoryId::Files => "files",
            CategoryId::Apps => "apps",
            CategoryId::Permissions => "permissions",
            CategoryId::AppData => "appdata",
            CategoryId::Contacts => "contacts",
            CategoryId::Messages => "messages",
            CategoryId::Calls => "calls",
            CategoryId::Calendar => "calendar",
            CategoryId::Wifi => "wifi",
            CategoryId::DeviceId => "deviceid",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            CategoryId::Photos => "Photos & videos",
            CategoryId::Files => "Files & downloads",
            CategoryId::Apps => "Apps",
            CategoryId::Permissions => "App permissions",
            CategoryId::AppData => "App data (logins, chats, game saves)",
            CategoryId::Contacts => "Contacts",
            CategoryId::Messages => "Messages",
            CategoryId::Calls => "Call history",
            CategoryId::Calendar => "Calendar",
            CategoryId::Wifi => "Wi-Fi networks",
            CategoryId::DeviceId => "Device ID",
        }
    }

    pub fn needs_root(self) -> bool {
        matches!(
            self,
            CategoryId::AppData | CategoryId::Wifi | CategoryId::DeviceId
        )
    }

    pub fn implemented(self) -> bool {
        matches!(self, CategoryId::Photos | CategoryId::Files)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NeedsRootHere,
    TargetNotRooted,
    MadeWithoutRoot,
    NotSelectedAtBackup,
    NotYetSupported,
}

impl Reason {
    pub fn message(self) -> &'static str {
        match self {
            Reason::NeedsRootHere => "Needs a rooted phone",
            Reason::TargetNotRooted => "This phone isn't rooted, so this can't be restored here",
            Reason::MadeWithoutRoot => "Not in this backup (it was made without root)",
            Reason::NotSelectedAtBackup => "Not in this backup",
            Reason::NotYetSupported => "Coming in a later version of phonehop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum Availability {
    Available,
    Locked(Reason),
    NotInBackup(Reason),
}

impl Availability {
    pub fn is_available(self) -> bool {
        self == Availability::Available
    }
    pub fn reason(self) -> Option<Reason> {
        match self {
            Availability::Available => None,
            Availability::Locked(r) | Availability::NotInBackup(r) => Some(r),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryState {
    pub category: CategoryId,
    pub availability: Availability,
}

pub fn backup_states(src: &DeviceInfo) -> Vec<CategoryState> {
    backup_states_with(src, CategoryId::implemented)
}

pub fn backup_states_with(
    src: &DeviceInfo,
    implemented: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let availability = if !implemented(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if c.needs_root() && !src.rooted() {
                Availability::Locked(Reason::NeedsRootHere)
            } else {
                Availability::Available
            };
            CategoryState {
                category: c,
                availability,
            }
        })
        .collect()
}

pub fn restore_states(
    contents: &[CategoryId],
    made_with_root: bool,
    target: &DeviceInfo,
) -> Vec<CategoryState> {
    restore_states_with(contents, made_with_root, target, CategoryId::implemented)
}

pub fn restore_states_with(
    contents: &[CategoryId],
    made_with_root: bool,
    target: &DeviceInfo,
    implemented: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let availability = if !implemented(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if !contents.contains(&c) {
                if c.needs_root() && !made_with_root {
                    Availability::NotInBackup(Reason::MadeWithoutRoot)
                } else {
                    Availability::NotInBackup(Reason::NotSelectedAtBackup)
                }
            } else if c.needs_root() && !target.rooted() {
                Availability::Locked(Reason::TargetNotRooted)
            } else {
                Availability::Available
            };
            CategoryState {
                category: c,
                availability,
            }
        })
        .collect()
}

pub fn parse_only(list: &str) -> Result<Vec<CategoryId>> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            CategoryId::from_id(s).ok_or_else(|| {
                let valid: Vec<&str> = CategoryId::ALL.iter().map(|c| c.id()).collect();
                Error::Usage(format!(
                    "unknown category `{s}`; valid: {}",
                    valid.join(", ")
                ))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::RootMode;
    use crate::device::DeviceInfo;

    fn phone(root: RootMode) -> DeviceInfo {
        DeviceInfo {
            serial: "S".into(),
            model: "M".into(),
            manufacturer: "X".into(),
            android_release: "14".into(),
            sdk: 34,
            abi: "arm64-v8a".into(),
            root,
        }
    }

    fn state(v: &[CategoryState], c: CategoryId) -> Availability {
        v.iter().find(|s| s.category == c).unwrap().availability
    }

    const ALL_IMPLEMENTED: fn(CategoryId) -> bool = |_| true;

    #[test]
    fn non_root_backup_locks_root_categories_but_shows_them() {
        let s = backup_states_with(&phone(RootMode::None), ALL_IMPLEMENTED);
        assert_eq!(s.len(), CategoryId::ALL.len());
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::NeedsRootHere)
        );
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::Locked(Reason::NeedsRootHere)
        );
        let s = backup_states_with(&phone(RootMode::Su), ALL_IMPLEMENTED);
        assert_eq!(state(&s, CategoryId::AppData), Availability::Available);
    }

    #[test]
    fn restore_root_data_to_unrooted_phone_is_locked() {
        let s = restore_states_with(
            &[CategoryId::Photos, CategoryId::AppData],
            true,
            &phone(RootMode::None),
            ALL_IMPLEMENTED,
        );
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::TargetNotRooted)
        );
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
    }

    #[test]
    fn restore_reasons_for_missing_categories() {
        let s = restore_states_with(
            &[CategoryId::Photos],
            false,
            &phone(RootMode::Adbd),
            ALL_IMPLEMENTED,
        );
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::NotInBackup(Reason::MadeWithoutRoot)
        );
        assert_eq!(
            state(&s, CategoryId::Contacts),
            Availability::NotInBackup(Reason::NotSelectedAtBackup)
        );
    }

    #[test]
    fn unimplemented_categories_say_so() {
        let s = backup_states(&phone(RootMode::Su));
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
        assert_eq!(
            state(&s, CategoryId::Apps),
            Availability::Locked(Reason::NotYetSupported)
        );
    }

    #[test]
    fn parse_only_and_ids() {
        assert_eq!(
            parse_only("photos, files").unwrap(),
            vec![CategoryId::Photos, CategoryId::Files]
        );
        let err = parse_only("photo").unwrap_err().to_string();
        assert!(err.contains("photo") && err.contains("photos"), "{err}");
        for c in CategoryId::ALL {
            assert_eq!(CategoryId::from_id(c.id()), Some(c));
        }
    }

    #[test]
    fn json_shape() {
        let v = serde_json::to_string(&CategoryState {
            category: CategoryId::AppData,
            availability: Availability::Locked(Reason::NeedsRootHere),
        })
        .unwrap();
        assert_eq!(
            v,
            r#"{"category":"appdata","availability":{"state":"locked","reason":"needs_root_here"}}"#
        );
        assert_eq!(
            serde_json::to_string(&Availability::Available).unwrap(),
            r#"{"state":"available"}"#
        );
    }
}
