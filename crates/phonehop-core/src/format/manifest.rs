use serde::{Deserialize, Serialize};

use crate::device::DeviceInfo;
use crate::model::capability::{BackupFacts, CategoryId, Reason};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub created_at: String,
    pub tool_version: String,
    pub source: DeviceInfo,
    pub categories: Vec<CategoryRecord>,
    pub parts: Vec<PartInfo>,
    pub options: BackupOptions,
    /// Slice 1b: one record per app in the backup (absent in 1a backups).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<AppRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryRecord {
    pub category: CategoryId,
    pub included: bool,
    /// Only the five reasons phonehop 0.1.0 knows (it fails on any other value here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    /// A reason added after 0.1.0 (0.1.0 ignores this field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_reason: Option<Reason>,
}

impl CategoryRecord {
    pub fn new(category: CategoryId, included: bool, reason: Option<Reason>) -> Self {
        let (reason, newer_reason) = match reason {
            Some(r) if !r.known_to_v010() => (None, Some(r)),
            r => (r, None),
        };
        CategoryRecord {
            category,
            included,
            reason,
            newer_reason,
        }
    }

    pub fn why(&self) -> Option<Reason> {
        self.newer_reason.or(self.reason)
    }
}

/// One app in a backup. Secrets (Wi-Fi, device IDs) never go here: `inspect --json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRecord {
    pub package: String,
    /// Folder under `apps/`: the package name, or `0001`… in an encrypted backup.
    pub key: String,
    pub version_code: u64,
    pub version_name: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer: Option<String>,
    /// File names in the APK series: `base.apk` first, then the splits.
    #[serde(default)]
    pub apks: Vec<String>,
    #[serde(default)]
    pub apk_bytes: u64,
    /// Runtime permissions granted at backup time (empty unless App permissions was picked).
    #[serde(default)]
    pub permissions: Vec<String>,
    /// Bytes of app data backed up (0 without App data).
    #[serde(default)]
    pub data_bytes: u64,
}

impl AppRecord {
    pub fn apk_series(&self) -> String {
        SeriesKind::AppApk {
            key: self.key.clone(),
        }
        .series()
    }
    pub fn data_series(&self) -> String {
        SeriesKind::AppData {
            key: self.key.clone(),
        }
        .series()
    }
}

/// What a part series holds, read from its name (spec §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesKind {
    Media {
        top: String,
    },
    AppApk {
        key: String,
    },
    AppData {
        key: String,
    },
    Wifi,
    DeviceId,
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
            _ => SeriesKind::Unknown,
        }
    }

    /// Parts of this series may say they belong to `c` (any, for a series only a newer
    /// phonehop knows).
    pub fn allows(&self, c: CategoryId) -> bool {
        match self {
            SeriesKind::Media { top } => crate::category::shared_storage::classify(top) == Some(c),
            SeriesKind::AppApk { .. } => c == CategoryId::Apps,
            SeriesKind::AppData { .. } => c == CategoryId::AppData,
            SeriesKind::Wifi => c == CategoryId::Wifi,
            SeriesKind::DeviceId => c == CategoryId::DeviceId,
            SeriesKind::Unknown => true,
        }
    }

    pub fn series(&self) -> String {
        match self {
            SeriesKind::Media { top } => format!("media/{top}"),
            SeriesKind::AppApk { key } => format!("apps/{key}/apk"),
            SeriesKind::AppData { key } => format!("apps/{key}/data"),
            SeriesKind::Wifi => "wifi".into(),
            SeriesKind::DeviceId => "deviceid".into(),
            SeriesKind::Unknown => String::new(),
        }
    }
}

/// An Android package name: dot-separated segments, each a letter then letters, digits or `_`.
pub fn valid_package(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.contains('.')
        && s.split('.').all(|seg| {
            let mut c = seg.chars();
            matches!(c.next(), Some(ch) if ch.is_ascii_alphabetic())
                && c.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        })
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartInfo {
    pub path: String,
    pub series: String,
    pub category: CategoryId,
    pub sha256: String,
    pub bytes: u64,
    pub entries: u64,
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupOptions {
    pub compression_level: i32,
    pub excludes: Vec<String>,
}

impl Manifest {
    pub fn contents(&self) -> Vec<CategoryId> {
        self.categories
            .iter()
            .filter(|c| c.included)
            .map(|c| c.category)
            .collect()
    }

    pub fn made_with_root(&self) -> bool {
        self.source.rooted()
    }

    pub fn facts(&self, encrypted: bool) -> BackupFacts {
        BackupFacts {
            contents: self.contents(),
            made_with_root: self.made_with_root(),
            encrypted,
        }
    }

    pub fn app(&self, package: &str) -> Option<&AppRecord> {
        self.apps.iter().find(|a| a.package == package)
    }

    /// The parts of one series, in order.
    pub fn parts_of(&self, series: &str) -> Vec<PartInfo> {
        self.parts
            .iter()
            .filter(|p| p.series == series)
            .cloned()
            .collect()
    }

    pub fn series(&self) -> Vec<(String, Vec<PartInfo>)> {
        let mut out: Vec<(String, Vec<PartInfo>)> = Vec::new();
        for p in &self.parts {
            match out.iter_mut().find(|(k, _)| *k == p.series) {
                Some((_, v)) => v.push(p.clone()),
                None => out.push((p.series.clone(), vec![p.clone()])),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::cmd::RootMode;
    use crate::format::header::Header;

    pub(crate) fn sample() -> Manifest {
        Manifest {
            format_version: 1,
            created_at: "2026-12-21T14:30:00Z".into(),
            tool_version: "0.1.0".into(),
            source: DeviceInfo {
                serial: "S".into(),
                model: "Pixel 7".into(),
                manufacturer: "Google".into(),
                android_release: "14".into(),
                sdk: 34,
                abi: "arm64-v8a".into(),
                root: RootMode::None,
            },
            categories: vec![
                CategoryRecord::new(CategoryId::Photos, true, None),
                CategoryRecord::new(CategoryId::AppData, false, Some(Reason::NeedsRootHere)),
            ],
            parts: vec![
                PartInfo {
                    path: "media/DCIM.0001.tar.zst".into(),
                    series: "media/DCIM".into(),
                    category: CategoryId::Photos,
                    sha256: "aa".into(),
                    bytes: 10,
                    entries: 2,
                    uncompressed_bytes: 1024,
                },
                PartInfo {
                    path: "media/Download.0001.tar.zst".into(),
                    series: "media/Download".into(),
                    category: CategoryId::Files,
                    sha256: "bb".into(),
                    bytes: 10,
                    entries: 2,
                    uncompressed_bytes: 1024,
                },
                PartInfo {
                    path: "media/DCIM.0002.tar.zst".into(),
                    series: "media/DCIM".into(),
                    category: CategoryId::Photos,
                    sha256: "cc".into(),
                    bytes: 10,
                    entries: 1,
                    uncompressed_bytes: 512,
                },
            ],
            options: BackupOptions {
                compression_level: 3,
                excludes: vec![],
            },
            apps: vec![app()],
        }
    }

    fn app() -> AppRecord {
        AppRecord {
            package: "com.example.chat".into(),
            key: "com.example.chat".into(),
            version_code: 7,
            version_name: "1.2".into(),
            min_sdk: 28,
            target_sdk: 34,
            installer: Some("com.android.vending".into()),
            apks: vec!["base.apk".into(), "split_config.de.apk".into()],
            apk_bytes: 1234,
            permissions: vec!["android.permission.CAMERA".into()],
            data_bytes: 0,
        }
    }

    #[test]
    fn series_kinds() {
        assert_eq!(
            SeriesKind::parse("media/DCIM"),
            SeriesKind::Media { top: "DCIM".into() }
        );
        assert_eq!(
            SeriesKind::parse("apps/com.example.chat/apk"),
            SeriesKind::AppApk {
                key: "com.example.chat".into()
            }
        );
        assert_eq!(
            SeriesKind::parse("apps/0003/data"),
            SeriesKind::AppData { key: "0003".into() }
        );
        assert_eq!(SeriesKind::parse("wifi"), SeriesKind::Wifi);
        assert_eq!(SeriesKind::parse("deviceid"), SeriesKind::DeviceId);
        for odd in [
            "apps/../apk",
            "apps/com.x/other",
            "media/a/b",
            "contacts",
            "apps/x/apk",
        ] {
            assert_eq!(SeriesKind::parse(odd), SeriesKind::Unknown, "{odd}");
        }
        let k = SeriesKind::AppApk { key: "0001".into() };
        assert_eq!(SeriesKind::parse(&k.series()), k);
        assert_eq!(app().apk_series(), "apps/com.example.chat/apk");
        assert_eq!(app().data_series(), "apps/com.example.chat/data");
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

    #[test]
    fn new_reasons_stay_out_of_the_1a_field() {
        let r = CategoryRecord::new(CategoryId::Wifi, false, Some(Reason::NeedsPassword));
        assert_eq!(
            (r.reason, r.newer_reason),
            (None, Some(Reason::NeedsPassword))
        );
        assert_eq!(r.why(), Some(Reason::NeedsPassword));
        let r = CategoryRecord::new(CategoryId::Wifi, false, Some(Reason::NeedsRootHere));
        assert_eq!(
            (r.reason, r.newer_reason),
            (Some(Reason::NeedsRootHere), None)
        );
    }

    #[test]
    fn a_1a_manifest_has_no_apps() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/backup-v0.1.0/plain/manifest.json");
        let m: Manifest = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(m.apps.is_empty());
        assert!(m.categories.iter().all(|c| c.newer_reason.is_none()));
        let f = m.facts(false);
        assert!(!f.encrypted && !f.made_with_root && f.contents.len() == 2);
    }

    /// The manifest types of phonehop 0.1.0 (copied from c37a46e): they must still parse
    /// a 1b manifest, so 0.1.0 can restore the media of a 1b backup.
    #[allow(dead_code)]
    mod v010 {
        use crate::device::DeviceInfo;
        use crate::format::manifest::{BackupOptions, PartInfo};
        use crate::model::capability::CategoryId;
        use serde::Deserialize;

        #[derive(Debug, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum Reason {
            NeedsRootHere,
            TargetNotRooted,
            MadeWithoutRoot,
            NotSelectedAtBackup,
            NotYetSupported,
        }

        #[derive(Debug, Deserialize)]
        pub struct CategoryRecord {
            pub category: CategoryId,
            pub included: bool,
            #[serde(default)]
            pub reason: Option<Reason>,
        }

        #[derive(Debug, Deserialize)]
        pub struct Manifest {
            pub format_version: u32,
            pub created_at: String,
            pub tool_version: String,
            pub source: DeviceInfo,
            pub categories: Vec<CategoryRecord>,
            pub parts: Vec<PartInfo>,
            pub options: BackupOptions,
        }
    }

    #[test]
    fn phonehop_0_1_0_parses_a_1b_manifest() {
        let mut m = sample();
        m.categories.push(CategoryRecord::new(
            CategoryId::Wifi,
            false,
            Some(Reason::NeedsPassword),
        ));
        m.parts.push(PartInfo {
            path: "apps/com.example.chat/apk.0001.tar.zst".into(),
            series: "apps/com.example.chat/apk".into(),
            category: CategoryId::Apps,
            sha256: "dd".into(),
            bytes: 10,
            entries: 2,
            uncompressed_bytes: 2048,
        });
        let json = serde_json::to_string(&m).unwrap();
        let old: v010::Manifest = serde_json::from_str(&json).unwrap();
        assert_eq!(old.parts.len(), 4);
        assert_eq!(old.categories.len(), 3);
        assert!(old.categories[2].reason.is_none() && !old.categories[2].included);
    }

    #[test]
    fn json_round_trip() {
        let m = sample();
        let s = serde_json::to_string_pretty(&m).unwrap();
        assert!(s.contains("\"category\": \"appdata\""));
        assert!(s.contains("\"reason\": \"needs_root_here\""));
        assert!(s.contains("\"apps\""));
        assert_eq!(serde_json::from_str::<Manifest>(&s).unwrap(), m);
    }

    #[test]
    fn contents_and_series() {
        let m = sample();
        assert_eq!(m.contents(), vec![CategoryId::Photos]);
        assert!(!m.made_with_root());
        let s = m.series();
        assert_eq!(
            s.iter()
                .map(|(k, v)| (k.as_str(), v.len()))
                .collect::<Vec<_>>(),
            vec![("media/DCIM", 2), ("media/Download", 1)]
        );
    }

    #[test]
    fn header_validation() {
        assert!(Header::new(true).validate().is_ok());
        let mut h = Header::new(false);
        h.version = 2;
        assert!(
            h.validate()
                .unwrap_err()
                .to_string()
                .contains("newer phonehop")
        );
        let mut h = Header::new(false);
        h.format = "something-else".into();
        assert!(h.validate().is_err());
        assert_eq!(
            Header::new(true).created_by,
            format!("phonehop {}", crate::VERSION)
        );
    }
}
