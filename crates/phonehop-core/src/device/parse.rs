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

/// For `find`: the names directly in a folder, for `parse_names`.
pub const LIST_NAMES: [&str; 5] = ["-mindepth", "1", "-maxdepth", "1", "-print0"];

/// For `find`: a folder and those below it, for `parse_paths`.
pub const LIST_FOLDERS: [&str; 3] = ["-type", "d", "-print0"];

/// The paths that `find … -print0` printed. A name can hold line breaks, but no NUL byte.
pub fn parse_paths(out: &str) -> impl Iterator<Item = &str> {
    out.split_terminator('\0')
}

/// The names that `find <folder>` printed with `LIST_NAMES`.
pub fn parse_names(out: &str, folder: &str) -> Vec<String> {
    parse_paths(out)
        .filter_map(|path| path.strip_prefix(folder)?.strip_prefix('/'))
        .map(str::to_string)
        .collect()
}

/// One line of `du -s -k` without its line break: the size in KB, and the path.
fn du_line(line: &str) -> Option<(u64, &str)> {
    let (kb, path) = line.split_once(['\t', ' '])?;
    Some((kb.parse().ok()?, path))
}

/// What `du -s -k` says of these paths, in KB; without those that it could not find. A path can
/// hold line breaks: only one that phonehop asked for is one.
pub fn du_sizes(out: &str, asked: &[String]) -> BTreeMap<String, u64> {
    let read = |out: &str| {
        let mut sizes = BTreeMap::new();
        let mut rest = out;
        while !rest.is_empty() {
            let known = du_line(rest).and_then(|(kb, from)| {
                let is_here = |p: &&String| from[p.len().min(from.len())..].starts_with('\n');
                let here = asked.iter().filter(|p| from.starts_with(p.as_str()));
                let path = here.filter(is_here).max_by_key(|p| p.len())?;
                Some((path, kb, &from[path.len() + 1..]))
            });
            rest = match known {
                Some((path, kb, after)) => {
                    sizes.insert(path.clone(), kb);
                    after
                }
                None => rest.split_once('\n').map_or("", |(_, after)| after),
            };
        }
        sizes
    };
    let mut sizes = read(out);
    if sizes.len() < asked.len() && out.contains("\r\n") {
        // adb on Windows, or a name that ends in a `\r`: here both can be.
        let mut others = read(&out.replace("\r\n", "\n"));
        others.append(&mut sizes);
        sizes = others;
    }
    sizes
}

/// The sum of what `du -s -k` says of the paths below `folder`, in KB.
pub fn du_sum_below(out: &str, folder: &str) -> u64 {
    let sizes = out.lines().filter_map(du_line);
    let below = sizes.filter(|(_, p)| p.strip_prefix(folder).is_some_and(|p| p.starts_with('/')));
    below.fold(0, |sum, (kb, _)| sum.saturating_add(kb))
}

/// Does `find`, or the `stat` that it runs, complain only about files that are gone? With a line
/// break in a name, one message has several lines.
pub fn says_only_gone(stderr: &str) -> bool {
    let mut ended = true;
    for line in stderr.lines() {
        let begins = line.starts_with("find: ") || line.starts_with("stat: ");
        if begins && !ended {
            return false;
        }
        ended = line.ends_with("No such file or directory");
    }
    ended && !stderr.trim().is_empty()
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

/// For `stat -c`: size, date and path. A name can hold line breaks, but no `/`, so `//` is in no
/// path and ends each one.
pub const STAT_FORMAT: &str = "%s %Y %n//";

/// For `find`: the files in a folder and below it, for `parse_stat_listing`.
#[rustfmt::skip]
pub const LIST_FILES: [&str; 8] = ["-type", "f", "-exec", "stat", "-c", STAT_FORMAT, "{}", "+"];

/// What `stat -c` printed with `STAT_FORMAT`, without a last file whose end did not arrive. A
/// file dated before 1970 counts as dated 1970.
pub fn parse_stat_listing(out: &str) -> Vec<FileStat> {
    let record = |r: &str| {
        let mut it = r.splitn(3, ' ');
        let size = it.next()?.parse().ok()?;
        let mtime = it.next()?.parse::<i64>().ok()?.max(0).unsigned_abs();
        let path = it.next().filter(|p| p.starts_with('/'))?.to_string();
        Some(FileStat { path, size, mtime })
    };
    let whole = out.rsplit_once("//\n").map_or("", |(whole, _)| whole);
    whole.split("//\n").filter_map(record).collect()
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
        let df = "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/fuse 61202244 3400000 57802244 6% /storage/emulated\n";
        assert_eq!(parse_df_available_kb(df).unwrap(), 57802244);
        let wrapped = "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/very-long-name\n 61202244 3400000 57802244 6% /data\n";
        assert_eq!(parse_df_available_kb(wrapped).unwrap(), 57802244);
        let s = parse_stat_listing("6 1577934245 /sdcard/Spike/with space/f é.txt//\n");
        assert_eq!(
            s,
            vec![FileStat {
                path: "/sdcard/Spike/with space/f é.txt".into(),
                size: 6,
                mtime: 1577934245
            }]
        );
        let s = parse_stat_listing("4 5 /sdcard/DCIM/a\n1 2 /b.jpg//\n6 7 /sdcard/c.jpg\n//\n");
        let paths: Vec<&str> = s.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["/sdcard/DCIM/a\n1 2 /b.jpg", "/sdcard/c.jpg\n"]);
        // The phone was lost in the middle of a name.
        assert_eq!(parse_stat_listing("4 5 /s/a.jpg//\n4 5 /s/b.j").len(), 1);
        assert_eq!(parse_stat_listing("4 5 /s/a.jpg"), vec![]);
        assert!(is_root_id("uid=0(root) gid=0(root)"));
        assert!(!is_root_id("uid=2000(shell)"));
    }

    /// A file dated before 1970 is still a file of the phone, and so is the one before it.
    #[test]
    fn a_date_before_1970_keeps_both_files_in_the_list() {
        let s = parse_stat_listing("5 1600000000 /sdcard/a.txt//\n3 -86400 /sdcard/b.txt//\n");
        let files: Vec<(&str, u64)> = s.iter().map(|f| (f.path.as_str(), f.mtime)).collect();
        assert_eq!(
            files,
            vec![("/sdcard/a.txt", 1_600_000_000), ("/sdcard/b.txt", 0)]
        );
    }

    #[test]
    fn du_is_read_by_the_paths_that_were_asked_for() {
        let asked = ["/s/a", "/s/a\nb", "/s/c ", "/s/d\r", "/s/gone"].map(String::from);
        let want = [("/s/a", 1), ("/s/a\nb", 2), ("/s/c ", 3), ("/s/d\r", 4)];
        let want: BTreeMap<String, u64> = want.map(|(p, kb)| (p.to_string(), kb)).into();
        let out = "1\t/s/a\n2\t/s/a\nb\n9\t/s/other\n3 /s/c \n4\t/s/d\r\n";
        assert_eq!(du_sizes(out, &asked), want);
        // As adb on Windows writes it.
        assert_eq!(du_sizes(&out.replace('\n', "\r\n"), &asked), want);
        assert_eq!(du_sizes("", &asked), BTreeMap::new());
        assert_eq!(du_sum_below("5\t/d/a\n7\t/d/b\n5\tc\n9\t/dd/x\n", "/d"), 12);
    }

    #[test]
    fn a_complaint_can_have_several_lines() {
        let gone = "No such file or directory";
        for (says, only) in [
            (
                format!("find: '/s/a': {gone}\nstat: '/s/b\nc': {gone}\n"),
                true,
            ),
            (
                format!("stat: '/s/a\nb': {gone}\nfind: /s/c: {gone}\n"),
                true,
            ),
            (
                format!("find: '/s/a': Permission denied\nstat: '/s/b': {gone}\n"),
                false,
            ),
            (
                format!("stat: '/s/b': {gone}\nfind: '/s/a': Permission denied\n"),
                false,
            ),
            (format!("stat: '/s/b': {gone}\nKilled\n"), false),
            (" \n".into(), false),
        ] {
            assert_eq!(says_only_gone(&says), only, "{says}");
        }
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
            let du = read("du.txt");
            assert!(du.lines().all(|l| du_line(l).is_some()), "{name}: {du}");
            assert!(
                parse_df_available_kb(&read("df.txt")).unwrap() > 0,
                "{name}"
            );
            // Recorded before `//` ended each path.
            let files = read("stat-listing.txt").replace('\n', "//\n");
            assert_eq!(parse_stat_listing(&files).len(), 1, "{name}");
            seen += 1;
        }
        assert!(seen >= 3, "expected fixtures for at least 3 API levels");
        let dev = std::fs::read_to_string(base.join("host/devices-l.txt")).unwrap();
        assert!(parse_devices_l(&dev).iter().any(|d| d.state == "device"));
    }
}
