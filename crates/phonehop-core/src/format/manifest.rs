use serde::{Deserialize, Serialize};

use crate::format::SeriesKind;
use crate::model::capability::{BackupFacts, Reason};
use crate::model::category::CategoryId;
use crate::model::phone::DeviceInfo;

/// The note about a backup of a phonehop that did not know app media.
pub const NO_APP_MEDIA: &str = "The phonehop that made this backup could not copy app media (what apps keep in Android/media, such as chat photos): it is not in this backup.";

/// The note about a backup of a phone that refused to show it.
const APP_MEDIA_REFUSED: &str = "The phone did not let phonehop read its app media (what apps keep in Android/media, such as chat photos): it is not in this backup.";

/// What a backup holds. The file has it in another shape: see `ManifestFile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "ManifestFile", into = "ManifestFile")]
pub struct Manifest {
    pub format_version: u32,
    pub created_at: String,
    pub tool_version: String,
    pub source: DeviceInfo,
    pub categories: Vec<CategoryRecord>,
    pub parts: Vec<PartInfo>,
    pub options: BackupOptions,
    /// Slice 1b: one record per app in the backup (absent in 1a backups).
    pub apps: Vec<AppRecord>,
}

/// `manifest.json`. phonehop 0.2.0 and older cannot read a manifest that has a category they
/// do not know, so the records of later ones are in a field of their own, which those versions
/// ignore, and the parts name such a category in `newer_category`.
#[derive(Serialize, Deserialize)]
struct ManifestFile {
    format_version: u32,
    created_at: String,
    tool_version: String,
    source: DeviceInfo,
    categories: Vec<CategoryRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    newer_categories: Vec<CategoryRecord>,
    parts: Vec<PartInfo>,
    options: BackupOptions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    apps: Vec<AppRecord>,
}

impl From<Manifest> for ManifestFile {
    fn from(m: Manifest) -> Self {
        let (categories, newer_categories) = m
            .categories
            .into_iter()
            .partition(|r| r.category.known_to_v020() == r.category);
        ManifestFile {
            format_version: m.format_version,
            created_at: m.created_at,
            tool_version: m.tool_version,
            source: m.source,
            categories,
            newer_categories,
            parts: m.parts,
            options: m.options,
            apps: m.apps,
        }
    }
}

impl From<ManifestFile> for Manifest {
    fn from(f: ManifestFile) -> Self {
        let mut categories = f.categories;
        categories.extend(f.newer_categories);
        Manifest {
            format_version: f.format_version,
            created_at: f.created_at,
            tool_version: f.tool_version,
            source: f.source,
            categories,
            parts: f.parts,
            options: f.options,
            apps: f.apps,
        }
    }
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
    /// How many contacts, calls, events or messages it holds (0.4). Never anything else about
    /// them: `inspect --json` prints the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// How many of the messages are MMS, with a picture or without: those take long to write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture_messages: Option<u64>,
}

impl CategoryRecord {
    pub fn new(category: CategoryId, included: bool, reason: Option<Reason>) -> Self {
        // 0.2.0 stops at a reason it does not know; `why` gives this one back.
        let reason = match reason {
            Some(Reason::NeedsAndroid12) => Some(Reason::NeedsNewerAndroid),
            r => r,
        };
        let (reason, newer_reason) = match reason {
            Some(r) if !r.known_to_v010() => (None, Some(r)),
            r => (r, None),
        };
        CategoryRecord {
            category,
            included,
            reason,
            newer_reason,
            count: None,
            picture_messages: None,
        }
    }

    pub fn counting(mut self, count: Option<u64>) -> Self {
        self.count = count;
        self
    }

    pub fn why(&self) -> Option<Reason> {
        match self.newer_reason.or(self.reason) {
            Some(Reason::NeedsNewerAndroid) if self.category.of_old_android() => {
                Some(Reason::NeedsAndroid12)
            }
            r => r,
        }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "PartInFile", into = "PartInFile")]
pub struct PartInfo {
    pub path: String,
    pub series: String,
    pub category: CategoryId,
    pub sha256: String,
    pub bytes: u64,
    pub entries: u64,
    pub uncompressed_bytes: u64,
}

/// A part in `manifest.json` (see `ManifestFile`).
#[derive(Serialize, Deserialize)]
struct PartInFile {
    path: String,
    series: String,
    /// Always one that phonehop 0.1.0 knows.
    category: CategoryId,
    /// The real one, when 0.2.0 and older do not know it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newer_category: Option<CategoryId>,
    sha256: String,
    bytes: u64,
    entries: u64,
    uncompressed_bytes: u64,
}

impl From<PartInfo> for PartInFile {
    fn from(p: PartInfo) -> Self {
        let category = p.category.known_to_v020();
        PartInFile {
            path: p.path,
            series: p.series,
            category,
            newer_category: (category != p.category).then_some(p.category),
            sha256: p.sha256,
            bytes: p.bytes,
            entries: p.entries,
            uncompressed_bytes: p.uncompressed_bytes,
        }
    }
}

impl From<PartInFile> for PartInfo {
    fn from(p: PartInFile) -> Self {
        PartInfo {
            path: p.path,
            series: p.series,
            category: p.newer_category.unwrap_or(p.category),
            sha256: p.sha256,
            bytes: p.bytes,
            entries: p.entries,
            uncompressed_bytes: p.uncompressed_bytes,
        }
    }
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
            unknown_to_maker: self.unknown_to_maker(),
            phone_too_old: self.phone_too_old(),
            source_lacks: self.source_lacks(),
        }
    }

    /// What the backup of another program lacks, and why. Empty for one that phonehop made.
    pub fn source_lacks(&self) -> Vec<(CategoryId, Reason)> {
        let lacks = |r: &CategoryRecord| {
            let why = r.why().filter(|why| why.is_of_another_source())?;
            (!r.included).then_some((r.category, why))
        };
        self.categories.iter().filter_map(lacks).collect()
    }

    /// Categories that the old phone's Android did not show.
    fn phone_too_old(&self) -> Vec<CategoryId> {
        let too_old = |r: &&CategoryRecord| !r.included && r.why() == Some(Reason::NeedsAndroid12);
        let records = self.categories.iter().filter(too_old);
        records.map(|r| r.category).collect()
    }

    /// How many entries of this kind it holds, if it says so.
    pub fn count(&self, category: CategoryId) -> Option<u64> {
        let record = self.categories.iter().find(|r| r.category == category);
        record.and_then(|r| r.count)
    }

    /// How many of its messages are MMS, if it says so.
    pub fn picture_messages(&self) -> Option<u64> {
        self.categories.iter().find_map(|r| r.picture_messages)
    }

    /// Categories that this phonehop can copy, and the one that made this backup could not yet:
    /// it did not know them, or said "in a later version".
    pub fn unknown_to_maker(&self) -> Vec<CategoryId> {
        CategoryId::ALL
            .into_iter()
            .filter(
                |c| match self.categories.iter().find(|r| r.category == *c) {
                    None => c.known_to_v020() != *c,
                    Some(r) => {
                        !r.included && r.why() == Some(Reason::NotYetSupported) && c.backup_ready()
                    }
                },
            )
            .collect()
    }

    /// What this backup lacks without the user's doing, and what only the job that made it said,
    /// if at all. Nobody may wipe the old phone without knowing. All of it is about app media.
    pub fn notes(&self) -> Vec<&'static str> {
        let refused = self.categories.iter().any(|r| {
            r.category == CategoryId::AppMedia
                && !r.included
                && r.why() == Some(Reason::NotReadable)
        });
        let unknown = self.unknown_to_maker().contains(&CategoryId::AppMedia);
        [(unknown, NO_APP_MEDIA), (refused, APP_MEDIA_REFUSED)]
            .into_iter()
            .filter_map(|(applies, note)| applies.then_some(note))
            .collect()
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
    use crate::format::header::Header;
    use crate::test_support::device_info;

    pub(crate) fn sample() -> Manifest {
        Manifest {
            format_version: 1,
            created_at: "2026-12-21T14:30:00Z".into(),
            tool_version: "0.1.0".into(),
            source: device_info("Pixel 7"),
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
            "contacts/x",
            "holograms",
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
        use crate::format::manifest::BackupOptions;
        use crate::model::phone::DeviceInfo;
        use serde::Deserialize;

        /// Its own list, also that of 0.2.0: no name can be added to it.
        #[derive(Debug, Deserialize, PartialEq, Eq, Clone, Copy)]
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
        pub struct PartInfo {
            pub path: String,
            pub series: String,
            pub category: CategoryId,
            pub sha256: String,
            pub bytes: u64,
            pub entries: u64,
            pub uncompressed_bytes: u64,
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

    /// The same for phonehop 0.2.0 (copied from its tag), which knows more reasons.
    #[allow(dead_code)]
    mod v020 {
        pub use super::v010::{CategoryId, PartInfo};
        use serde::Deserialize;

        #[derive(Debug, Deserialize)]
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

        #[derive(Debug, Deserialize)]
        pub struct CategoryRecord {
            pub category: CategoryId,
            pub included: bool,
            #[serde(default)]
            pub reason: Option<Reason>,
            #[serde(default)]
            pub newer_reason: Option<Reason>,
        }

        #[derive(Debug, Deserialize)]
        pub struct Manifest {
            pub categories: Vec<CategoryRecord>,
            pub parts: Vec<PartInfo>,
        }
    }

    fn with_app_media(included: bool, why: Option<Reason>) -> Manifest {
        let mut m = sample();
        let c = CategoryId::AppMedia;
        m.categories.push(CategoryRecord::new(c, included, why));
        if included {
            m.parts.push(PartInfo {
                path: "appmedia/com.example.chat.0001.tar.zst".into(),
                series: "appmedia/com.example.chat".into(),
                category: c,
                sha256: "ee".into(),
                bytes: 10,
                entries: 2,
                uncompressed_bytes: 1024,
            });
        }
        m
    }

    /// Both read the backup, see no category they do not know, and find App media under one
    /// that they cannot restore from this series: 0.1.0 restores no apps at all, and 0.2.0
    /// goes by the name of the series.
    #[test]
    fn older_versions_read_a_manifest_with_app_media() {
        for (included, why) in [(true, None), (false, Some(Reason::NotReadable))] {
            let m = with_app_media(included, why);
            let json = serde_json::to_string(&m).unwrap();
            let v010: v010::Manifest = serde_json::from_str(&json).unwrap();
            let v020: v020::Manifest = serde_json::from_str(&json).unwrap();
            assert_eq!(v010.categories.len(), 2, "only what they know");
            assert_eq!(v020.categories.len(), 2);
            if included {
                assert_eq!(v010.parts[3].category, v010::CategoryId::Apps);
                assert_eq!(v020.parts[3].category, v020::CategoryId::Apps);
            }
            assert_eq!(serde_json::from_str::<Manifest>(&json).unwrap(), m);
        }
    }

    /// What this phonehop knows stays where it was: a manifest without App media has none of
    /// the new fields.
    #[test]
    fn a_manifest_without_app_media_looks_as_before() {
        let json = serde_json::to_string(&sample()).unwrap();
        assert!(!json.contains("newer_categor"), "{json}");
    }

    /// The next category that is added this way, read by this phonehop.
    #[test]
    fn a_newer_category_is_read_as_other() {
        let mut v = serde_json::to_value(with_app_media(true, None)).unwrap();
        v["newer_categories"][0]["category"] = "holograms".into();
        v["parts"][3]["newer_category"] = "holograms".into();
        let m: Manifest = serde_json::from_value(v).unwrap();
        assert_eq!(m.categories[2].category, CategoryId::Other);
        assert_eq!(m.parts[3].category, CategoryId::Other);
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

    /// 0.2.0 stops at a reason it does not know, so the lock of an old Android is written as the
    /// one it knows, and read back with the right words.
    #[test]
    fn the_lock_of_an_old_android_is_written_for_old_readers() {
        let r = CategoryRecord::new(CategoryId::Calls, false, Some(Reason::NeedsAndroid12));
        assert_eq!(
            (r.reason, r.newer_reason),
            (None, Some(Reason::NeedsNewerAndroid))
        );
        assert_eq!(r.why(), Some(Reason::NeedsAndroid12));
        let w = CategoryRecord::new(CategoryId::Wifi, false, Some(Reason::NeedsNewerAndroid));
        assert_eq!(w.why(), Some(Reason::NeedsNewerAndroid));
    }

    /// In 0.1.0 apps were "coming later", up to 0.3 contacts. What this phonehop cannot copy
    /// either is still coming, and no reason to call the maker of its own backups an older one.
    #[test]
    fn an_older_backup_says_that_its_maker_could_not_copy_them() {
        let mut m = sample();
        let later = |c| CategoryRecord::new(c, false, Some(Reason::NotYetSupported));
        m.categories = CategoryId::ALL.into_iter().map(later).collect();
        let ready = CategoryId::ALL.into_iter().filter(|c| c.backup_ready());
        assert_eq!(m.unknown_to_maker(), ready.collect::<Vec<_>>());
        // No record at all: a backup made by hand, or by a test.
        m.categories.clear();
        assert_eq!(m.unknown_to_maker(), [CategoryId::AppMedia]);
    }

    /// Both ignore the counts, and skip a series whose category they call "coming later".
    #[test]
    fn older_versions_read_a_manifest_with_contacts() {
        let mut m = sample();
        let contacts = CategoryRecord::new(CategoryId::Contacts, true, None).counting(Some(312));
        m.categories.push(contacts);
        m.categories.push(CategoryRecord::new(
            CategoryId::Calls,
            false,
            Some(Reason::NeedsAndroid12),
        ));
        m.categories.push(CategoryRecord {
            picture_messages: Some(40),
            ..CategoryRecord::new(CategoryId::Messages, true, None).counting(Some(900))
        });
        m.parts.push(PartInfo {
            path: "contacts.0001.tar.zst".into(),
            series: "contacts".into(),
            category: CategoryId::Contacts,
            ..m.parts[0].clone()
        });
        let text = serde_json::to_string(&m).unwrap();
        let v010: v010::Manifest = serde_json::from_str(&text).unwrap();
        let v020: v020::Manifest = serde_json::from_str(&text).unwrap();
        assert_eq!(v010.parts[3].category, v010::CategoryId::Contacts);
        assert_eq!(v020.categories.len(), 5);
        let again: Manifest = serde_json::from_str(&text).unwrap();
        assert_eq!(again, m);
        assert_eq!(again.count(CategoryId::Contacts), Some(312));
        assert_eq!(again.count(CategoryId::Photos), None);
        assert_eq!(again.picture_messages(), Some(40));
        assert_eq!(sample().picture_messages(), None);
        assert_eq!(text.matches("picture_messages").count(), 1, "{text}");
    }

    #[test]
    fn a_reason_from_a_newer_phonehop_is_read_as_other() {
        for (field, value) in [("reason", "needs_a_nose"), ("newer_reason", "needs_a_nose")] {
            let json = serde_json::json!({"category": "wifi", "included": false, field: value});
            let r: CategoryRecord = serde_json::from_value(json).unwrap();
            assert_eq!(r.why(), Some(Reason::Other), "{field}");
        }
        assert!(!Reason::Other.known_to_v010());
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
