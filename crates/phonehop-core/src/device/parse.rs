use std::collections::BTreeMap;

use crate::model::phone::{DeviceInfo, RootMode};
use crate::{Error, Result};

pub fn parse_getprop(out: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in out.lines() {
        let Some(rest) = line.trim().strip_prefix('[') else {
            continue;
        };
        let Some((k, v)) = rest.split_once("]: [") else {
            continue;
        };
        let Some(v) = v.strip_suffix(']') else {
            continue;
        };
        m.insert(k.to_string(), v.to_string());
    }
    m
}

pub fn info_from_props(
    serial: &str,
    p: &BTreeMap<String, String>,
    root: RootMode,
) -> Result<DeviceInfo> {
    let get = |k: &str| p.get(k).filter(|v| !v.is_empty()).cloned();
    let sdk = get("ro.build.version.sdk")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| Error::Parse("missing ro.build.version.sdk".into()))?;
    Ok(DeviceInfo {
        serial: serial.to_string(),
        model: get("ro.product.model").unwrap_or_else(|| "unknown".into()),
        manufacturer: get("ro.product.manufacturer").unwrap_or_else(|| "unknown".into()),
        android_release: get("ro.build.version.release").unwrap_or_else(|| "unknown".into()),
        sdk,
        abi: get("ro.product.cpu.abi").unwrap_or_else(|| "unknown".into()),
        root,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedDevice {
    pub serial: String,
    pub state: String,
    pub model: Option<String>,
}

pub fn parse_devices_l(out: &str) -> Vec<ListedDevice> {
    out.lines()
        .filter(|l| {
            !l.trim().is_empty() && !l.starts_with("List of devices") && !l.starts_with('*')
        })
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let serial = it.next()?.to_string();
            let mut state = it.next()?.to_string();
            if state == "no" {
                state = "no permissions".into();
            }
            let model = l
                .split_whitespace()
                .find_map(|t| t.strip_prefix("model:"))
                .map(str::to_string);
            Some(ListedDevice {
                serial,
                state,
                model,
            })
        })
        .collect()
}

/// The names that `ls -1a` printed. None when it printed nothing at all, which is an answer
/// that got lost: a folder shows at least `.`, and the shared storage, where Android 11 and
/// newer leave that out, holds folders that Android made.
pub fn parse_ls(out: &str) -> Option<Vec<String>> {
    (!out.is_empty()).then(|| names(out))
}

fn names(out: &str) -> Vec<String> {
    out.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty() && *l != "." && *l != "..")
        .map(str::to_string)
        .collect()
}

pub fn parse_du_k(out: &str) -> Vec<(String, u64)> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim_end();
            let idx = l.find(char::is_whitespace)?;
            let kb = l[..idx].parse().ok()?;
            Some((l[idx..].trim_start().to_string(), kb))
        })
        .collect()
}

pub fn parse_df_available_kb(out: &str) -> Result<u64> {
    let line = out
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| Error::Parse("empty df output".into()))?;
    let t: Vec<&str> = line.split_whitespace().collect();
    let idx = match t.len() {
        n if n >= 6 => 3,
        5 => 2,
        _ => return Err(Error::Parse(format!("unexpected df line: {line}"))),
    };
    t[idx]
        .parse()
        .map_err(|_| Error::Parse(format!("unexpected df line: {line}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub path: String,
    pub size: u64,
    pub mtime: u64,
}

/// Output of `stat -c '%s %Y %n'`, one file per line. A line that is not `size mtime path`
/// is the rest of the previous name: file names can contain newlines.
pub fn parse_stat_listing(out: &str) -> Vec<FileStat> {
    // Every path is a full one, so a line of a name that holds a line break does not start
    // a file of its own. A file dated before 1970 counts as dated 1970.
    let record = |l: &str| {
        let mut it = l.splitn(3, ' ');
        let size = it.next()?.parse().ok()?;
        let mtime = it.next()?.parse::<i64>().ok()?.max(0).unsigned_abs();
        let path = it.next().filter(|p| p.starts_with('/'))?.to_string();
        Some(FileStat { path, size, mtime })
    };
    let mut files: Vec<FileStat> = Vec::new();
    for l in out.strip_suffix('\n').unwrap_or(out).split('\n') {
        match (record(l), files.last_mut()) {
            (Some(f), _) => files.push(f),
            (None, Some(prev)) => {
                prev.path.push('\n');
                prev.path.push_str(l);
            }
            (None, None) => {}
        }
    }
    files
}

pub fn is_root_id(out: &str) -> bool {
    out.contains("uid=0(")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::phone::RootMode;

    #[test]
    fn getprop_inline() {
        let p = parse_getprop(
            "[ro.product.model]: [Pixel 7]\n[ro.build.version.sdk]: [34]\ngarbage\n[x]: []\n",
        );
        assert_eq!(p["ro.product.model"], "Pixel 7");
        assert_eq!(p["ro.build.version.sdk"], "34");
        assert_eq!(p["x"], "");
    }

    #[test]
    fn info_requires_sdk() {
        let mut p = parse_getprop("[ro.product.model]: [Pixel 7]\n");
        assert!(info_from_props("S", &p, RootMode::None).is_err());
        p.insert("ro.build.version.sdk".into(), "34".into());
        let i = info_from_props("S", &p, RootMode::Su).unwrap();
        assert_eq!(
            (i.sdk, i.model.as_str(), i.root),
            (34, "Pixel 7", RootMode::Su)
        );
        assert_eq!(i.manufacturer, "unknown");
    }

    #[test]
    fn devices_l() {
        let out = "List of devices attached\n\
                   emulator-5554          device product:sdk_gphone64 model:sdk_gphone64_arm64 device:emu64a transport_id:1\n\
                   R5CT123                unauthorized usb:1-1 transport_id:2\n\
                   ABC                    no permissions (user in plugdev group); see [http://developer.android.com/tools/device.html] usb:1-2\n\n";
        let d = parse_devices_l(out);
        assert_eq!(d.len(), 3);
        assert_eq!(
            d[0],
            ListedDevice {
                serial: "emulator-5554".into(),
                state: "device".into(),
                model: Some("sdk_gphone64_arm64".into())
            }
        );
        assert_eq!(d[1].state, "unauthorized");
        assert_eq!(d[2].state, "no permissions");
    }

    #[test]
    fn ls_du_df_stat() {
        assert_eq!(
            parse_ls(".\n..\nDCIM\nMy Music\n\n").unwrap(),
            vec!["DCIM", "My Music"]
        );
        // Trailing spaces are part of a name; only a CR line ending is dropped.
        assert_eq!(
            parse_ls("Notes \nDCIM\r\n").unwrap(),
            vec!["Notes ", "DCIM"]
        );
        assert_eq!(parse_ls(".\n..\n"), Some(vec![]));
        assert_eq!(parse_ls(""), None);
        assert_eq!(
            parse_du_k("12\t/sdcard/DCIM\n3 /sdcard/My Music\n"),
            vec![
                ("/sdcard/DCIM".to_string(), 12),
                ("/sdcard/My Music".to_string(), 3)
            ]
        );
        let df = "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/fuse 61202244 3400000 57802244 6% /storage/emulated\n";
        assert_eq!(parse_df_available_kb(df).unwrap(), 57802244);
        let wrapped = "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/very-long-name\n 61202244 3400000 57802244 6% /data\n";
        assert_eq!(parse_df_available_kb(wrapped).unwrap(), 57802244);
        let s = parse_stat_listing("bad line\n6 1577934245 /sdcard/Spike/with space/f é.txt\n");
        assert_eq!(
            s,
            vec![FileStat {
                path: "/sdcard/Spike/with space/f é.txt".into(),
                size: 6,
                mtime: 1577934245
            }]
        );
        // A name with a newline arrives as two lines: the second one continues the path.
        let s = parse_stat_listing("4 5 /sdcard/DCIM/a\nb.jpg\n6 7 /sdcard/DCIM/c.jpg\n");
        let paths: Vec<&str> = s.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["/sdcard/DCIM/a\nb.jpg", "/sdcard/DCIM/c.jpg"]);
        assert!(is_root_id("uid=0(root) gid=0(root)"));
        assert!(!is_root_id("uid=2000(shell)"));
    }

    /// A file dated before 1970 is still a file of the phone, and so is the one before it.
    #[test]
    fn a_date_before_1970_keeps_both_files_in_the_list() {
        let s = parse_stat_listing("5 1600000000 /sdcard/a.txt\n3 -86400 /sdcard/b.txt\n");
        let files: Vec<(&str, u64)> = s.iter().map(|f| (f.path.as_str(), f.mtime)).collect();
        assert_eq!(
            files,
            vec![("/sdcard/a.txt", 1_600_000_000), ("/sdcard/b.txt", 0)]
        );
        // A line of a name is not a file of its own unless it holds a whole path.
        let s = parse_stat_listing("4 5 /sdcard/a\n12 34 b.jpg\n");
        let paths: Vec<&str> = s.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["/sdcard/a\n12 34 b.jpg"]);
    }

    #[test]
    fn real_fixtures_parse() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mut seen = 0;
        for entry in std::fs::read_dir(&base).unwrap() {
            let dir = entry.unwrap().path();
            let name = dir.file_name().unwrap().to_string_lossy().to_string();
            let Some(api) = name.strip_prefix("api") else {
                continue;
            };
            let api: u32 = api.parse().unwrap();
            // Some folders (api37) hold only app and system captures, not those of the storage.
            if !dir.join("getprop.txt").exists() {
                continue;
            }
            let read = |f: &str| {
                std::fs::read_to_string(dir.join(f))
                    .unwrap()
                    .replace('\r', "")
            };
            let props = parse_getprop(&read("getprop.txt"));
            let info = info_from_props("x", &props, RootMode::None).unwrap();
            assert_eq!(info.sdk, api, "{name}");
            assert!(
                parse_ls(&read("ls-root.txt"))
                    .unwrap()
                    .iter()
                    .any(|n| n == "DCIM"),
                "{name}"
            );
            assert!(!parse_du_k(&read("du.txt")).is_empty(), "{name}");
            assert!(
                parse_df_available_kb(&read("df.txt")).unwrap() > 0,
                "{name}"
            );
            assert_eq!(
                parse_stat_listing(&read("stat-listing.txt")).len(),
                1,
                "{name}"
            );
            seen += 1;
        }
        assert!(seen >= 3, "expected fixtures for at least 3 API levels");
        let dev = std::fs::read_to_string(base.join("host/devices-l.txt")).unwrap();
        assert!(parse_devices_l(&dev).iter().any(|d| d.state == "device"));
    }
}
