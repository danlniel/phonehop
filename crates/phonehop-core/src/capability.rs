//! What can be backed up or restored, and why not. Computed once here; every face renders it.

use serde::{Deserialize, Serialize};

use crate::device::DeviceInfo;
use crate::{Error, Result};

/// Wi-Fi networks are added with `cmd wifi add-network`, which exists from Android 11.
pub const WIFI_RESTORE_MIN_SDK: u32 = 30;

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

    /// Backing this up needs root on the source phone.
    pub fn needs_root(self) -> bool {
        matches!(
            self,
            CategoryId::AppData | CategoryId::Wifi | CategoryId::DeviceId
        )
    }

    /// Restoring this needs root on the target phone (Wi-Fi needs a newer Android instead).
    pub fn restore_needs_root(self) -> bool {
        matches!(self, CategoryId::AppData | CategoryId::DeviceId)
    }

    /// Lowest target SDK a restore of this works on (0: any).
    pub fn restore_min_sdk(self) -> u32 {
        match self {
            CategoryId::Wifi => WIFI_RESTORE_MIN_SDK,
            _ => 0,
        }
    }

    /// Holds passwords or logins, so it only goes into encrypted backups.
    pub fn holds_secrets(self) -> bool {
        matches!(
            self,
            CategoryId::AppData | CategoryId::Wifi | CategoryId::DeviceId
        )
    }

    /// Part of easy mode's "everything": device IDs only when picked (restoring them
    /// restarts the phone's screen).
    pub fn default_selected(self) -> bool {
        self != CategoryId::DeviceId
    }

    /// Has one item per app.
    pub fn per_app(self) -> bool {
        matches!(
            self,
            CategoryId::Apps | CategoryId::Permissions | CategoryId::AppData
        )
    }

    /// This build can back it up.
    pub fn backup_ready(self) -> bool {
        matches!(
            self,
            CategoryId::Photos
                | CategoryId::Files
                | CategoryId::Apps
                | CategoryId::Permissions
                | CategoryId::AppData
                | CategoryId::Wifi
                | CategoryId::DeviceId
        )
    }

    /// This build can restore it.
    pub fn restore_ready(self) -> bool {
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
    NeedsPassword,
    MadeWithoutPassword,
    NeedsNewerAndroid,
}

impl Reason {
    pub fn message(self) -> &'static str {
        match self {
            Reason::NeedsRootHere => "Needs a rooted phone",
            Reason::TargetNotRooted => "This phone isn't rooted, so this can't be restored here",
            Reason::MadeWithoutRoot => "Not in this backup (it was made without root)",
            Reason::NotSelectedAtBackup => "Not in this backup",
            Reason::NotYetSupported => "Coming in a later version of phonehop",
            Reason::NeedsPassword => {
                "Contains passwords and logins: set a backup password to include it"
            }
            Reason::MadeWithoutPassword => "Not in this backup (it was made without a password)",
            Reason::NeedsNewerAndroid => "Needs a newer Android version on this phone",
        }
    }

    /// phonehop 0.1.0 can parse this value in a manifest's `reason` field.
    pub fn known_to_v010(self) -> bool {
        matches!(
            self,
            Reason::NeedsRootHere
                | Reason::TargetNotRooted
                | Reason::MadeWithoutRoot
                | Reason::NotSelectedAtBackup
                | Reason::NotYetSupported
        )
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

/// States on the source phone. `encrypted`: the backup will have a password.
pub fn backup_states(src: &DeviceInfo, encrypted: bool) -> Vec<CategoryState> {
    backup_states_with(src, encrypted, CategoryId::backup_ready)
}

pub fn backup_states_with(
    src: &DeviceInfo,
    encrypted: bool,
    ready: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let availability = if !ready(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if c.needs_root() && !src.rooted() {
                Availability::Locked(Reason::NeedsRootHere)
            } else if c.holds_secrets() && !encrypted {
                Availability::Locked(Reason::NeedsPassword)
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

/// What a backup holds, as far as restore states need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFacts {
    pub contents: Vec<CategoryId>,
    pub made_with_root: bool,
    pub encrypted: bool,
}

pub fn restore_states(facts: &BackupFacts, target: &DeviceInfo) -> Vec<CategoryState> {
    restore_states_with(facts, target, CategoryId::restore_ready)
}

pub fn restore_states_with(
    facts: &BackupFacts,
    target: &DeviceInfo,
    ready: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let availability = if !ready(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if !facts.contents.contains(&c) {
                if c.needs_root() && !facts.made_with_root {
                    Availability::NotInBackup(Reason::MadeWithoutRoot)
                } else if c.holds_secrets() && !facts.encrypted {
                    Availability::NotInBackup(Reason::MadeWithoutPassword)
                } else {
                    Availability::NotInBackup(Reason::NotSelectedAtBackup)
                }
            } else if c.restore_needs_root() && !target.rooted() {
                Availability::Locked(Reason::TargetNotRooted)
            } else if target.sdk < c.restore_min_sdk() {
                Availability::Locked(Reason::NeedsNewerAndroid)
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

/// One item inside a category (spec §5.1): an app, for Apps, App permissions and App data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemState {
    pub category: CategoryId,
    pub item: String,
    pub availability: Availability,
    /// The one-line reason with numbers, when the plain reason is not enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The Android version users know for an SDK level.
pub fn android_release(sdk: u32) -> &'static str {
    match sdk {
        0..=27 => "8 or older",
        28 => "9",
        29 => "10",
        30 => "11",
        31 | 32 => "12",
        33 => "13",
        34 => "14",
        35 => "15",
        36 => "16",
        37 => "17",
        _ => "a newer version",
    }
}

/// An app can only be installed on a phone at least as new as its `minSdk`.
pub fn app_restore_state(
    category: CategoryId,
    package: &str,
    min_sdk: u32,
    target: &DeviceInfo,
) -> ItemState {
    let (availability, detail) = if min_sdk > target.sdk {
        (
            Availability::Locked(Reason::NeedsNewerAndroid),
            Some(format!(
                "needs Android {}+, this phone has {}",
                android_release(min_sdk),
                target.android_release
            )),
        )
    } else {
        (Availability::Available, None)
    };
    ItemState {
        category,
        item: package.to_string(),
        availability,
        detail,
    }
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

    fn phone(root: RootMode, sdk: u32, release: &str) -> DeviceInfo {
        DeviceInfo {
            serial: "S".into(),
            model: "M".into(),
            manufacturer: "X".into(),
            android_release: release.into(),
            sdk,
            abi: "arm64-v8a".into(),
            root,
        }
    }

    fn p14(root: RootMode) -> DeviceInfo {
        phone(root, 34, "14")
    }

    fn state(v: &[CategoryState], c: CategoryId) -> Availability {
        v.iter().find(|s| s.category == c).unwrap().availability
    }

    fn facts(contents: &[CategoryId], root: bool, encrypted: bool) -> BackupFacts {
        BackupFacts {
            contents: contents.to_vec(),
            made_with_root: root,
            encrypted,
        }
    }

    const ALL_READY: fn(CategoryId) -> bool = |_| true;

    #[test]
    fn non_root_backup_locks_root_categories_but_shows_them() {
        let s = backup_states_with(&p14(RootMode::None), true, ALL_READY);
        assert_eq!(s.len(), CategoryId::ALL.len());
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
        assert_eq!(state(&s, CategoryId::Apps), Availability::Available);
        for c in [CategoryId::AppData, CategoryId::Wifi, CategoryId::DeviceId] {
            assert_eq!(
                state(&s, c),
                Availability::Locked(Reason::NeedsRootHere),
                "{c:?}"
            );
        }
        let s = backup_states_with(&p14(RootMode::Su), true, ALL_READY);
        assert_eq!(state(&s, CategoryId::AppData), Availability::Available);
    }

    #[test]
    fn a_backup_without_password_holds_no_secrets() {
        let s = backup_states_with(&p14(RootMode::Adbd), false, ALL_READY);
        for c in [CategoryId::AppData, CategoryId::Wifi, CategoryId::DeviceId] {
            assert_eq!(
                state(&s, c),
                Availability::Locked(Reason::NeedsPassword),
                "{c:?}"
            );
        }
        assert_eq!(state(&s, CategoryId::Apps), Availability::Available);
        assert_eq!(state(&s, CategoryId::Permissions), Availability::Available);
        // Root comes first: the password would not help a phone without root.
        let s = backup_states_with(&p14(RootMode::None), false, ALL_READY);
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::NeedsRootHere)
        );
    }

    #[test]
    fn restore_root_data_to_unrooted_phone_is_locked() {
        let f = facts(
            &[
                CategoryId::Photos,
                CategoryId::AppData,
                CategoryId::DeviceId,
            ],
            true,
            true,
        );
        let s = restore_states_with(&f, &p14(RootMode::None), ALL_READY);
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::TargetNotRooted)
        );
        assert_eq!(
            state(&s, CategoryId::DeviceId),
            Availability::Locked(Reason::TargetNotRooted)
        );
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
    }

    #[test]
    fn wifi_restore_needs_android_11_not_root() {
        let f = facts(&[CategoryId::Wifi], true, true);
        let s = restore_states_with(&f, &phone(RootMode::None, 30, "11"), ALL_READY);
        assert_eq!(state(&s, CategoryId::Wifi), Availability::Available);
        let s = restore_states_with(&f, &phone(RootMode::Su, 29, "10"), ALL_READY);
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::Locked(Reason::NeedsNewerAndroid)
        );
    }

    #[test]
    fn restore_reasons_for_missing_categories() {
        let s = restore_states_with(
            &facts(&[CategoryId::Photos], false, true),
            &p14(RootMode::Adbd),
            ALL_READY,
        );
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::NotInBackup(Reason::MadeWithoutRoot)
        );
        assert_eq!(
            state(&s, CategoryId::Contacts),
            Availability::NotInBackup(Reason::NotSelectedAtBackup)
        );
        let s = restore_states_with(
            &facts(&[CategoryId::Photos], true, false),
            &p14(RootMode::Adbd),
            ALL_READY,
        );
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::NotInBackup(Reason::MadeWithoutPassword)
        );
    }

    #[test]
    fn categories_this_build_cannot_handle_say_so() {
        let s = backup_states(&p14(RootMode::Su), true);
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
        assert_eq!(
            state(&s, CategoryId::Contacts),
            Availability::Locked(Reason::NotYetSupported)
        );
        let s = restore_states(
            &facts(&[CategoryId::Contacts], true, true),
            &p14(RootMode::Su),
        );
        assert_eq!(
            state(&s, CategoryId::Contacts),
            Availability::Locked(Reason::NotYetSupported)
        );
    }

    #[test]
    fn device_id_is_only_picked_on_purpose() {
        assert!(!CategoryId::DeviceId.default_selected());
        assert!(
            CategoryId::ALL
                .iter()
                .filter(|c| **c != CategoryId::DeviceId)
                .all(|c| c.default_selected())
        );
        assert!(CategoryId::Apps.per_app() && CategoryId::AppData.per_app());
        assert!(!CategoryId::Wifi.per_app());
    }

    #[test]
    fn an_app_for_a_newer_android_is_locked_with_numbers() {
        let target = phone(RootMode::None, 30, "11");
        let s = app_restore_state(CategoryId::Apps, "com.example.chat", 31, &target);
        assert_eq!(
            s.availability,
            Availability::Locked(Reason::NeedsNewerAndroid)
        );
        assert_eq!(
            s.detail.as_deref(),
            Some("needs Android 12+, this phone has 11")
        );
        let s = app_restore_state(CategoryId::Apps, "com.example.chat", 28, &target);
        assert_eq!(s.availability, Availability::Available);
        assert_eq!(s.detail, None);
    }

    #[test]
    fn only_1a_reasons_are_known_to_v010() {
        for r in [
            Reason::NeedsRootHere,
            Reason::TargetNotRooted,
            Reason::MadeWithoutRoot,
            Reason::NotSelectedAtBackup,
            Reason::NotYetSupported,
        ] {
            assert!(r.known_to_v010());
        }
        for r in [
            Reason::NeedsPassword,
            Reason::MadeWithoutPassword,
            Reason::NeedsNewerAndroid,
        ] {
            assert!(!r.known_to_v010());
        }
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
            availability: Availability::Locked(Reason::NeedsPassword),
        })
        .unwrap();
        assert_eq!(
            v,
            r#"{"category":"appdata","availability":{"state":"locked","reason":"needs_password"}}"#
        );
        assert_eq!(
            serde_json::to_string(&Availability::Available).unwrap(),
            r#"{"state":"available"}"#
        );
    }
}
