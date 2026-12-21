use serde::{Deserialize, Serialize};

use crate::capability::{CategoryId, Reason};
use crate::device::DeviceInfo;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub created_at: String,
    pub tool_version: String,
    pub source: DeviceInfo,
    pub categories: Vec<CategoryRecord>,
    pub parts: Vec<PartInfo>,
    pub options: BackupOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryRecord {
    pub category: CategoryId,
    pub included: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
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
    use crate::cmd::RootMode;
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
                CategoryRecord {
                    category: CategoryId::Photos,
                    included: true,
                    reason: None,
                },
                CategoryRecord {
                    category: CategoryId::AppData,
                    included: false,
                    reason: Some(Reason::NeedsRootHere),
                },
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
        }
    }

    #[test]
    fn json_round_trip() {
        let m = sample();
        let s = serde_json::to_string_pretty(&m).unwrap();
        assert!(s.contains("\"category\": \"appdata\""));
        assert!(s.contains("\"reason\": \"needs_root_here\""));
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
