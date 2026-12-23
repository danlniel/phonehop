//! The categories, and which folder of the phone belongs to which.

use serde::{Deserialize, Serialize};

use super::storage_name::storage_key;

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
    /// Any other value in a backup: a newer phonehop wrote it. Never written, and not in
    /// `ALL`, so nobody can pick it.
    #[serde(other)]
    Other,
}

impl CategoryId {
    /// The categories this phonehop knows.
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
            CategoryId::Other => "other",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == s)
    }

    /// An item's name in events and reports: `photos:DCIM`, `apps:com.example.chat`.
    pub fn item(self, name: &str) -> String {
        format!("{}:{name}", self.id())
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
            CategoryId::Other => "Data only a newer phonehop knows",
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
        self.backup_ready()
    }
}

pub const PHOTO_DIRS: [&str; 3] = ["DCIM", "Pictures", "Movies"];

/// On some phone this name is the `Android` folder: on the newest ones names compare the
/// most loosely.
pub fn may_be_android(name: &str) -> bool {
    storage_key(name, u32::MAX) == "android"
}

/// The category of a top-level folder a phone lists; None for `Android` and for `.`, `..`.
/// Shared storage ignores case: no phone lists `Android` and `android` apart.
pub fn classify(name: &str) -> Option<CategoryId> {
    if name.eq_ignore_ascii_case("android") {
        return None;
    }
    match name {
        "." | ".." => None,
        n if PHOTO_DIRS.contains(&n) => Some(CategoryId::Photos),
        _ => Some(CategoryId::Files),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_top_level() {
        assert_eq!(classify("DCIM"), Some(CategoryId::Photos));
        assert_eq!(classify("Movies"), Some(CategoryId::Photos));
        assert_eq!(classify("Download"), Some(CategoryId::Files));
        assert_eq!(classify("Android"), None);
        assert_eq!(classify(".."), None);
    }

    /// Shared storage ignores case. A name with an invisible character is the `Android`
    /// folder only on some phones: where a phone lists it apart, it is a folder of files.
    #[test]
    fn android_in_any_case_is_android() {
        for name in ["android", "ANDROID"] {
            assert_eq!(classify(name), None, "{name:?}");
        }
        assert_eq!(classify("And\u{ad}roid"), Some(CategoryId::Files));
        for name in ["Android", "android", "And\u{ad}roid", "\u{200b}Android"] {
            assert!(may_be_android(name), "{name:?}");
        }
        assert!(!may_be_android("Androids"));
    }
}
