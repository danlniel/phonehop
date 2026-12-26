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
    AppMedia,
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
    pub const ALL: [CategoryId; 12] = [
        CategoryId::Photos,
        CategoryId::Files,
        CategoryId::AppMedia,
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

    /// What Android's own content providers hold, copied with phonehop's helper, in the order of
    /// a job: with contacts there first, calls and messages show names.
    pub const PHONE_DATA: [CategoryId; 4] = [
        CategoryId::Contacts,
        CategoryId::Calls,
        CategoryId::Calendar,
        CategoryId::Messages,
    ];

    pub fn id(self) -> &'static str {
        match self {
            CategoryId::Photos => "photos",
            CategoryId::Files => "files",
            CategoryId::AppMedia => "appmedia",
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
            CategoryId::AppMedia => "App media (chat photos, voice notes)",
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

    /// Lowest SDK on which adb's shell may read this (0: any).
    pub fn backup_min_sdk(self) -> u32 {
        match self {
            CategoryId::Messages => 29,
            CategoryId::Calls => 31,
            _ => 0,
        }
    }

    /// Lowest target SDK a restore of this works on (0: any).
    pub fn restore_min_sdk(self) -> u32 {
        match self {
            CategoryId::Wifi => WIFI_RESTORE_MIN_SDK,
            // A restore first reads what is there.
            c => c.backup_min_sdk(),
        }
    }

    /// Locked on an old Android with the words "Needs Android 12 or newer".
    pub fn of_old_android(self) -> bool {
        self.backup_min_sdk() > 0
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
            CategoryId::AppMedia | CategoryId::Apps | CategoryId::Permissions | CategoryId::AppData
        )
    }

    /// This build can back it up.
    pub fn backup_ready(self) -> bool {
        self != CategoryId::Other
    }

    /// "1 contact", "312 contacts".
    pub fn entries(self, n: u64) -> String {
        let one = match self {
            CategoryId::Contacts => "contact",
            CategoryId::Calls => "call",
            CategoryId::Calendar => "event",
            CategoryId::Messages => "message",
            _ if n == 1 => return "1 entry".into(),
            _ => return format!("{n} entries"),
        };
        format!("{n} {one}{}", if n == 1 { "" } else { "s" })
    }

    /// This build can restore it.
    pub fn restore_ready(self) -> bool {
        self.backup_ready()
    }

    /// What a backup calls this category for phonehop 0.2.0 and older, which cannot read a
    /// backup with a category they do not know. They must not be able to restore the one
    /// named here either: 0.1.0 goes by the category alone, and writes what it finds in the
    /// parts of a category it knows.
    pub fn known_to_v020(self) -> CategoryId {
        match self {
            CategoryId::AppMedia => CategoryId::Apps,
            c => c,
        }
    }
}

/// What no backup of this phonehop contains. The README and docs/how-phonehop-keeps-data-safe.md
/// use the same words.
pub const NOT_COPIED: &[&str] = &[
    "RCS chats (the messaging app keeps them for itself)",
    "message drafts and messages that were not sent",
    "voicemail",
    "blocked numbers",
    "an SD card",
    "a work profile",
    "Samsung's Secure Folder",
    "apps that came with the phone (only their app media)",
];

/// "a, b, or c".
fn or_list(things: &[&str]) -> String {
    let (last, others) = things.split_last().unwrap_or((&"", &[]));
    format!("{}, or {last}", others.join(", "))
}

/// `NOT_COPIED` for the user, where "Backup is OK" could be read as "everything is in it".
pub fn not_copied() -> String {
    let list = or_list(NOT_COPIED);
    format!("This version of phonehop does not copy {list}.")
}

/// The same in two sentences, for a small window: each fits in it.
pub fn not_copied_in_two() -> [String; 2] {
    let (first, rest) = NOT_COPIED.split_at(NOT_COPIED.len() / 2);
    let (first, rest) = (or_list(first), or_list(rest));
    [
        format!("This version of phonehop does not copy {first}."),
        format!("Nor does it copy {rest}."),
    ]
}

pub const PHOTO_DIRS: [&str; 3] = ["DCIM", "Pictures", "Movies"];

/// Where apps keep files for the user, each in a folder with its package name.
pub const APP_MEDIA_DIR: &str = "Android/media";

impl CategoryId {
    /// What the report calls this folder of shared storage: `photos:DCIM`, and
    /// `appmedia:<app>` for `Android/media/<app>`.
    pub fn folder_item(self, folder: &str) -> String {
        let app = folder.strip_prefix(APP_MEDIA_DIR);
        self.item(app.and_then(|a| a.strip_prefix('/')).unwrap_or(folder))
    }
}

/// The folder of shared storage that one item covers: `DCIM` for `DCIM/Camera/a.jpg`, and
/// `Android/media/<app>` for everything in it.
pub fn item_folder(path: &str) -> &str {
    let names = match path.strip_prefix(APP_MEDIA_DIR) {
        Some(rest) if rest.starts_with('/') => 3,
        _ => 1,
    };
    let end = path.match_indices('/').nth(names - 1).map(|(i, _)| i);
    &path[..end.unwrap_or(path.len())]
}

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

    #[test]
    fn the_folder_of_an_item() {
        for (path, folder) in [
            ("DCIM/Camera/a.jpg", "DCIM"),
            ("notes.txt", "notes.txt"),
            ("Android/media/com.a.b/x/y.jpg", "Android/media/com.a.b"),
            ("Android/media/com.a.b", "Android/media/com.a.b"),
            ("Android/mediaX/a", "Android"),
            ("Android/data/com.a.b/x", "Android"),
        ] {
            assert_eq!(item_folder(path), folder, "{path}");
        }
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

    /// A category that this phonehop learns to back up has to leave the list.
    #[test]
    fn the_list_of_what_is_not_copied_has_every_category_that_is_not_ready() {
        for c in CategoryId::ALL {
            let listed = NOT_COPIED.contains(&c.label().to_lowercase().as_str());
            assert_eq!(listed, !c.backup_ready(), "{c:?}");
        }
    }

    #[test]
    fn two_sentences_name_all_that_is_not_copied() {
        let two = not_copied_in_two().join(" ");
        for (says, times) in NOT_COPIED.iter().map(|n| (*n, 1)).chain([(" or ", 2)]) {
            assert_eq!(two.matches(says).count(), times, "{says}: {two}");
            assert!(not_copied().contains(says), "{says}");
        }
    }

    #[test]
    fn entries_are_named_in_words() {
        let of = |c: CategoryId| [c.entries(0), c.entries(1), c.entries(312)];
        assert_eq!(
            of(CategoryId::Contacts),
            ["0 contacts", "1 contact", "312 contacts"]
        );
        assert_eq!(of(CategoryId::Calls), ["0 calls", "1 call", "312 calls"]);
        assert_eq!(
            of(CategoryId::Calendar),
            ["0 events", "1 event", "312 events"]
        );
        assert_eq!(
            of(CategoryId::Messages),
            ["0 messages", "1 message", "312 messages"]
        );
        assert_eq!(
            of(CategoryId::Wifi),
            ["0 entries", "1 entry", "312 entries"]
        );
    }

    #[test]
    fn the_docs_say_the_same_about_what_is_not_copied() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        let sentence = not_copied();
        assert!(sentence.starts_with("This version of phonehop does not copy RCS chats "));
        assert!(read("README.md").contains(&sentence), "{sentence}");
        let page = read("docs/how-phonehop-keeps-data-safe.md");
        for what in NOT_COPIED {
            assert!(sentence.contains(what), "{what}");
            assert!(page.contains(what), "{what}");
        }
    }
}
