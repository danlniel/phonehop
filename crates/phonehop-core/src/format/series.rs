//! Part series: their names, and what each one holds.

use crate::model::category::{APP_MEDIA_DIR, CategoryId, classify};
use crate::model::package_name::valid_package;

/// What a part series holds, read from its name (spec §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesKind {
    Media {
        top: String,
    },
    /// What is in one folder of `Android/media`, named after the app it belongs to.
    AppMedia {
        name: String,
    },
    AppApk {
        key: String,
    },
    AppData {
        key: String,
    },
    Wifi,
    DeviceId,
    Contacts,
    Calls,
    Calendar,
    Messages,
    /// From a newer phonehop, or damaged: skipped with a warning.
    Unknown,
}

impl SeriesKind {
    pub fn parse(series: &str) -> SeriesKind {
        if let Some(top) = series.strip_prefix("media/") {
            return if top.is_empty() || top.contains('/') {
                SeriesKind::Unknown
            } else {
                SeriesKind::Media { top: top.into() }
            };
        }
        if let Some(name) = series.strip_prefix("appmedia/") {
            return if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
                SeriesKind::Unknown
            } else {
                SeriesKind::AppMedia { name: name.into() }
            };
        }
        if let Some(rest) = series.strip_prefix("apps/") {
            if let Some((key, what)) = rest.split_once('/') {
                if valid_key(key) {
                    match what {
                        "apk" => return SeriesKind::AppApk { key: key.into() },
                        "data" => return SeriesKind::AppData { key: key.into() },
                        _ => {}
                    }
                }
            }
            return SeriesKind::Unknown;
        }
        match series {
            "wifi" => SeriesKind::Wifi,
            "deviceid" => SeriesKind::DeviceId,
            "contacts" => SeriesKind::Contacts,
            "calls" => SeriesKind::Calls,
            "calendar" => SeriesKind::Calendar,
            "messages" => SeriesKind::Messages,
            _ => SeriesKind::Unknown,
        }
    }

    /// Parts of this series may say they belong to `c` (any, for a series only a newer
    /// phonehop knows).
    pub fn allows(&self, c: CategoryId) -> bool {
        match self {
            SeriesKind::Media { top } => classify(top) == Some(c),
            SeriesKind::AppMedia { .. } => c == CategoryId::AppMedia,
            SeriesKind::AppApk { .. } => c == CategoryId::Apps,
            SeriesKind::AppData { .. } => c == CategoryId::AppData,
            SeriesKind::Wifi => c == CategoryId::Wifi,
            SeriesKind::DeviceId => c == CategoryId::DeviceId,
            SeriesKind::Contacts => c == CategoryId::Contacts,
            SeriesKind::Calls => c == CategoryId::Calls,
            SeriesKind::Calendar => c == CategoryId::Calendar,
            SeriesKind::Messages => c == CategoryId::Messages,
            SeriesKind::Unknown => true,
        }
    }

    /// The category its name says it holds; None for a series only a newer phonehop knows.
    pub fn category(&self) -> Option<CategoryId> {
        match self {
            SeriesKind::Media { top } => classify(top),
            SeriesKind::AppMedia { .. } => Some(CategoryId::AppMedia),
            SeriesKind::AppApk { .. } => Some(CategoryId::Apps),
            SeriesKind::AppData { .. } => Some(CategoryId::AppData),
            SeriesKind::Wifi => Some(CategoryId::Wifi),
            SeriesKind::DeviceId => Some(CategoryId::DeviceId),
            SeriesKind::Contacts => Some(CategoryId::Contacts),
            SeriesKind::Calls => Some(CategoryId::Calls),
            SeriesKind::Calendar => Some(CategoryId::Calendar),
            SeriesKind::Messages => Some(CategoryId::Messages),
            SeriesKind::Unknown => None,
        }
    }

    pub fn series(&self) -> String {
        match self {
            SeriesKind::Media { top } => format!("media/{top}"),
            SeriesKind::AppMedia { name } => format!("appmedia/{name}"),
            SeriesKind::AppApk { key } => format!("apps/{key}/apk"),
            SeriesKind::AppData { key } => format!("apps/{key}/data"),
            SeriesKind::Wifi => "wifi".into(),
            SeriesKind::DeviceId => "deviceid".into(),
            SeriesKind::Contacts => "contacts".into(),
            SeriesKind::Calls => "calls".into(),
            SeriesKind::Calendar => "calendar".into(),
            SeriesKind::Messages => "messages".into(),
            SeriesKind::Unknown => String::new(),
        }
    }

    /// The series of one item of shared storage: `DCIM`, `Android/media/<app>`.
    pub fn of_folder(folder: &str) -> SeriesKind {
        let app = folder
            .strip_prefix(APP_MEDIA_DIR)
            .and_then(|rest| rest.strip_prefix('/'));
        match app {
            Some(name) => SeriesKind::AppMedia { name: name.into() },
            None => SeriesKind::Media { top: folder.into() },
        }
    }

    /// The folder of shared storage it holds: the paths of its entries begin with it. None for
    /// a series that is not from shared storage.
    pub fn folder(&self) -> Option<String> {
        match self {
            SeriesKind::Media { top } => Some(top.clone()),
            SeriesKind::AppMedia { name } => Some(format!("{APP_MEDIA_DIR}/{name}")),
            _ => None,
        }
    }
}

fn valid_key(k: &str) -> bool {
    valid_package(k) || (k.len() >= 4 && k.bytes().all(|b| b.is_ascii_digit()))
}

/// The `apps/<key>/` folder of the `index`-th app: its package name, or a number when the
/// backup is encrypted (part names must not leak which apps someone has).
pub fn app_key(package: &str, index: usize, encrypted: bool) -> String {
    if encrypted {
        format!("{:04}", index + 1)
    } else {
        package.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_of_shared_storage() {
        let of = SeriesKind::of_folder("Android/media/com.example.chat");
        assert_eq!(of.series(), "appmedia/com.example.chat");
        assert_eq!(SeriesKind::parse(&of.series()), of);
        assert_eq!(of.folder().unwrap(), "Android/media/com.example.chat");
        assert!(of.allows(CategoryId::AppMedia) && !of.allows(CategoryId::Apps));
        let dcim = SeriesKind::of_folder("DCIM");
        assert_eq!(dcim.series(), "media/DCIM");
        assert_eq!(dcim.folder().unwrap(), "DCIM");
        assert_eq!(SeriesKind::Wifi.folder(), None);
        for odd in [
            "appmedia/",
            "appmedia/..",
            "appmedia/.",
            "appmedia/a/b",
            "appmedia/a\0",
        ] {
            assert_eq!(SeriesKind::parse(odd), SeriesKind::Unknown, "{odd:?}");
        }
    }

    #[test]
    fn series_of_the_phone_helper() {
        for (name, kind, category) in [
            ("contacts", SeriesKind::Contacts, CategoryId::Contacts),
            ("calls", SeriesKind::Calls, CategoryId::Calls),
            ("calendar", SeriesKind::Calendar, CategoryId::Calendar),
            ("messages", SeriesKind::Messages, CategoryId::Messages),
        ] {
            assert_eq!(SeriesKind::parse(name), kind);
            assert_eq!(kind.series(), name);
            assert_eq!(name, category.id());
            assert_eq!(kind.category(), Some(category));
            assert!(kind.allows(category) && !kind.allows(CategoryId::Files));
            assert_eq!(kind.folder(), None);
            let below = format!("{name}/x");
            assert_eq!(SeriesKind::parse(&below), SeriesKind::Unknown, "{below}");
        }
    }

    #[test]
    fn package_names_and_keys() {
        for ok in ["com.example.chat", "org.phonehop.e2e", "a.b_c.D9"] {
            assert!(valid_package(ok), "{ok}");
        }
        for bad in [
            "", "chat", "../x.y", "com.x/y", "1com.x", "com..x", "com.x y", "com.é.x",
        ] {
            assert!(!valid_package(bad), "{bad}");
        }
        assert_eq!(app_key("com.example.chat", 0, false), "com.example.chat");
        assert_eq!(app_key("com.example.chat", 0, true), "0001");
        assert_eq!(app_key("com.example.chat", 41, true), "0042");
    }
}
