//! Copies an app's data folders into the backup.

use crate::category::app_data::long_links::LongLinks;
use crate::category::app_data::{
    DataFolder, DataStats, cannot_list, force_stop, list_folder, need_root,
};
use crate::category::phone_tar::{self, StoredNames};
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};
use crate::error::one_line;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::{Error, Result};

/// The app is force-stopped, then each existing location is read with one root `tar -c`.
pub fn backup(
    dev: &dyn Device,
    pkg: &str,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    need_root(dev)?;
    force_stop(dev, pkg)?;
    let mut stats = DataStats::default();
    let mut unreadable = Vec::new();
    for loc in DataFolder::ALL {
        let folder = loc.find(dev, pkg)?;
        let Some(names) = list_folder(dev, &folder)? else {
            // Not every app has the others, but each has this one: Android made it when it
            // installed the app.
            if loc == DataFolder::Ce {
                return Err(cannot_list(&folder, "No such file or directory"));
            }
            continue;
        };
        // In shared storage `lib` is no link to the app's code: it may hold the user's files.
        if let Some(view) = loc.view(pkg).filter(|_| names.iter().any(|n| n == "lib")) {
            let shown = view
                .trim_start_matches(STORAGE_ROOT)
                .trim_start_matches('/');
            stats.warnings.push(format!(
                "left out {shown}/lib: phonehop never touches lib, cache and code_cache folders"
            ));
        }
        let names: Vec<String> = names
            .into_iter()
            .filter(|n| !loc.never_touches(n))
            .map(|n| format!("./{n}"))
            .collect();
        if names.is_empty() {
            continue;
        }
        let long_links = LongLinks::find(dev, loc, &folder)?;
        let excluded = long_links.patterns.iter();
        let cmd = Cmd::new("tar")
            .args(["-c", "-f", "-", "-C", folder.as_str()])
            .args(excluded.flat_map(|p| ["--exclude", p.as_str()]))
            .args(names)
            .root();
        let own = loc.targets_of_links(pkg);
        let source = writer.source();
        let prefix = format!("{}/", loc.prefix());
        let mut stored = StoredNames::new(&prefix, loc.is_in_shared_storage(), source);
        let copied = phone_tar::copy(dev, &cmd, writer, progress, |entry| {
            let path = entry.path_bytes();
            let raw = String::from_utf8_lossy(&path);
            let Ok(rel) = safe_rel_path(&raw) else {
                stats.warnings.push(format!("skipped unsafe path {raw}"));
                return Ok(None);
            };
            let Some(kind) = phone_tar::entry_kind(entry, &rel, &own, &mut stats.warnings, source)?
            else {
                return Ok(None);
            };
            let is_folder = kind == EntryKind::Dir;
            let rel = stored.store(&path, &rel, is_folder, &mut stats.warnings);
            if let Some(size) = kind.file_size() {
                stats.files += 1;
                stats.bytes += size;
            }
            Ok(Some(EntryMeta {
                path: format!("{}/{rel}", loc.prefix()),
                mtime: entry.header().mtime().unwrap_or(0),
                mode: entry.header().mode().unwrap_or(0o600),
                kind,
            }))
        });
        let out = match (copied.end, &long_links.unread) {
            (Err(Error::Phone(end)), Some(why)) if copied.stopped_at_link => {
                return Err(Error::Phone(format!(
                    "{end}; phonehop could not read it on its own, either: {why}"
                )));
            }
            (end, _) => end?,
        };
        long_links.store(writer, loc, &own, &mut stats.warnings)?;
        if out.code != 0 {
            match phone_tar::unread(&out.stderr) {
                Some(files) => unreadable.extend(files),
                None => unreadable.push(one_line(&out.stderr)),
            }
            stats.warnings.push(format!(
                "some {} files could not be read (tar exit {}): {}",
                loc.prefix(),
                out.code,
                one_line(&out.stderr)
            ));
        }
    }
    if stats.files == 0 && !unreadable.is_empty() {
        return Err(Error::Phone(format!(
            "the phone could not read any file of {pkg}: {}",
            phone_tar::name_some(&unreadable)
        )));
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::app_data::tests::{
        P, backed_up, backup_of, names, rooted, seed, seeded, writer,
    };
    use crate::fake_phone::FakeApp;
    use crate::format::part_reader::open_part;

    #[test]
    fn backs_up_four_locations_without_caches_or_lib() {
        let tmp = tempfile::tempdir().unwrap();
        let parts = backed_up(tmp.path());
        let names = names(tmp.path(), &parts);
        for want in [
            "ce/files/hello.txt",
            "ce/shared_prefs/p.xml",
            "de/files/de.txt",
            "ext/files/ext.txt",
            "obb/main.7.obb",
        ] {
            assert!(names.iter().any(|n| n == want), "{want} in {names:?}");
        }
        assert!(
            names
                .iter()
                .all(|n| !n.contains("cache") && !n.starts_with("ce/lib") && !n.contains("stale")),
            "{names:?}"
        );
        assert!(names.iter().all(|n| {
            ["ce/", "de/", "ext/", "obb/"]
                .iter()
                .any(|p| n.starts_with(p))
        }));
    }

    /// In the app's private folder `lib` is the link to its code. In shared storage it is a
    /// folder like any other. Caches are left out without a word.
    #[test]
    fn a_lib_folder_in_shared_storage_is_not_left_out_in_silence() {
        for (place, prefix) in [("data", "ext"), ("obb", "obb")] {
            let tmp = tempfile::tempdir().unwrap();
            let d = rooted(34);
            seed(&d);
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let stats = backup(&d, P, &mut w, &mut |_| {}).unwrap();
            assert_eq!(stats.warnings, Vec::<String>::new());
            d.put_file(&format!("/data/media/0/Android/{place}/{P}/lib/a"), b"a", 1);
            let mut w = writer(tmp.path(), &format!("apps/{P}/more"));
            let stats = backup(&d, P, &mut w, &mut |_| {}).unwrap();
            let left_out = format!("left out Android/{place}/{P}/lib: ");
            assert_eq!(stats.warnings.len(), 1, "{:?}", stats.warnings);
            assert!(
                stats.warnings[0].starts_with(&left_out),
                "{:?}",
                stats.warnings
            );
            let names = names(tmp.path(), &w.finish().unwrap());
            assert!(
                names
                    .iter()
                    .all(|n| !n.starts_with(&format!("{prefix}/lib")))
            );
        }
    }

    /// Every app has a `ce` folder. When it cannot be listed (not unlocked since the restart,
    /// root taken away, the app moved to an SD card), the backup would lack the app's data.
    #[test]
    fn app_data_that_cannot_be_listed_is_an_error_not_an_empty_app() {
        for (code, why) in [
            (1, "No such file or directory"),
            (1, "Permission denied"),
            (-1, "timed out"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let d = rooted(34);
            seed(&d);
            d.fail_next(&format!("find /data/data/{P} -mindepth"), code, why);
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let err = backup(&d, P, &mut w, &mut |_| {}).unwrap_err().to_string();
            assert!(err.contains(why) && err.contains("/data/data/"), "{err}");
        }
    }

    /// adb before 35.0.1 ends with 0 when it loses the phone.
    #[test]
    fn a_list_without_anything_is_a_lost_phone_not_an_empty_folder() {
        for folder in [
            format!("/data/data/{P}"),
            format!("/data/user_de/0/{P}"),
            format!("/data/media/0/Android/data/{P}"),
            format!("/data/media/0/Android/obb/{P}"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let d = rooted(34);
            seed(&d);
            d.cut_next_answer_to(&format!("find {folder} -mindepth"), 0, 0);
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let result = backup(&d, P, &mut w, &mut |_| {});
            assert!(
                matches!(result, Err(crate::Error::DeviceGone(_))),
                "{folder}"
            );
        }
    }

    #[test]
    fn a_folder_with_a_line_break_in_its_name_is_backed_up() {
        let d = rooted(34);
        seed(&d);
        d.put_file(&format!("/data/data/{P}/a\nb\r/x.db"), b"x", 1);
        let tmp = tempfile::tempdir().unwrap();
        let (before, _) = backup_of(&d, tmp.path());
        d.put_file(&format!("/data/data/{P}/a\nb\r/y.db"), b"y", 1);
        let tmp = tempfile::tempdir().unwrap();
        let (after, _) = backup_of(&d, tmp.path());
        assert_eq!(after.files, before.files + 1, "{after:?}");
    }

    /// Not every app has the other three folders. That they are not there is fine, that the
    /// phone does not say is not.
    #[test]
    fn only_a_folder_that_is_not_there_is_left_out() {
        for folder in [
            format!("/data/user_de/0/{P}"),
            format!("/data/media/0/Android/data/{P}"),
            format!("/data/media/0/Android/obb/{P}"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let d = rooted(34);
            seed(&d);
            d.fail_next(
                &format!("find {folder} -mindepth"),
                1,
                &format!("find: {folder}: No such file or directory"),
            );
            let (stats, _) = backup_of(&d, tmp.path());
            assert!(stats.files >= 2 && stats.warnings.is_empty(), "{stats:?}");

            let tmp = tempfile::tempdir().unwrap();
            d.fail_next(
                &format!("find {folder} -mindepth"),
                1,
                &format!("find: {folder}: Permission denied\nfind: .: I/O error\n"),
            );
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let err = backup(&d, P, &mut w, &mut |_| {}).unwrap_err().to_string();
            let said = "Permission denied find: .: I/O error";
            assert!(err.ends_with(said), "one line: {folder}: {err:?}");
        }
    }

    #[test]
    fn a_name_that_is_no_text_is_stored_changed_and_named() {
        let phone = seeded();
        phone.put_file(&format!("/data/data/{P}/files/bad"), b"1", 1);
        phone.name_is_no_text(&format!("/data/data/{P}/files/bad"), b"b\xe4d");
        let tmp = tempfile::tempdir().unwrap();
        let (stats, parts) = backup_of(&phone, tmp.path());
        assert_eq!(
            stats.warnings,
            [
                "ce/files/b\\xe4d: its name is not valid text, so a restore will write it as ce/files/b\u{fffd}d"
            ]
        );
        let names = names(tmp.path(), &parts);
        assert!(
            names.contains(&"ce/files/b\u{fffd}d".to_string()),
            "{names:?}"
        );
    }

    /// In shared storage `a` and `A` are the same name; in the app's private folders they are two.
    #[test]
    fn names_that_differ_only_in_case_get_a_number_only_in_shared_storage() {
        let media = format!("/data/media/0/Android/{{}}/{P}");
        for (prefix, folder, second) in [
            ("ce", format!("/data/data/{P}"), "\u{fffd}A"),
            ("de", format!("/data/user_de/0/{P}"), "\u{fffd}A"),
            ("ext", media.replace("{}", "data"), "\u{fffd}A (2)"),
            ("obb", media.replace("{}", "obb"), "\u{fffd}A (2)"),
        ] {
            let dev = seeded();
            for (file, name) in [("1", b"\xd6a"), ("2", b"\xcaA")] {
                dev.put_file(&format!("{folder}/{file}"), b"1", 1);
                dev.name_is_no_text(&format!("{folder}/{file}"), name);
            }
            let tmp = tempfile::tempdir().unwrap();
            let (stats, parts) = backup_of(&dev, tmp.path());
            assert_eq!(stats.warnings.len(), 2, "{stats:?}");
            let names = names(tmp.path(), &parts);
            for name in ["\u{fffd}a", second] {
                let want = format!("{prefix}/{name}");
                assert!(names.contains(&want), "{want} in {names:?}");
            }
        }
    }

    #[test]
    fn an_app_of_which_no_file_could_be_read_is_an_error() {
        let files = format!("/data/data/{P}/files");
        for sdk in [30, 34] {
            let phone = |unreadable: &[&str]| {
                let dev = rooted(sdk);
                dev.install_app(FakeApp::new(P, 7));
                for name in ["a", "b", "c\nd"] {
                    dev.put_file(&format!("{files}/{name}"), b"1", 1);
                }
                for name in unreadable {
                    dev.tar_cannot_open(&format!("{files}/{name}"));
                }
                let tmp = tempfile::tempdir().unwrap();
                let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
                backup(&dev, P, &mut w, &mut |_| {})
            };
            let error = phone(&["a", "b", "c\nd"]).unwrap_err().to_string();
            assert!(error.contains("could not read any file"), "{sdk}: {error}");
            assert!(!error.contains('\n'), "one line: {error:?}");
            let stats = phone(&["a", "b"]).unwrap();
            assert_eq!((stats.files, stats.warnings.len()), (1, 1), "{stats:?}");
            assert!(!stats.warnings[0].contains('\n'), "one line: {stats:?}");
        }
        // A folder can hold nothing but a socket: an error for tar, but no file is missing.
        let dev = rooted(34);
        dev.install_app(FakeApp::new(P, 7));
        dev.put_dir(&files, 1);
        dev.set_tar_exit(1);
        let tmp = tempfile::tempdir().unwrap();
        let (stats, _) = backup_of(&dev, tmp.path());
        assert_eq!((stats.files, stats.warnings.len()), (0, 1), "{stats:?}");
    }

    #[test]
    fn an_app_whose_folders_cannot_be_listed_is_an_error() {
        let app = format!("/data/data/{P}");
        for sdk in [28, 29, 30, 34] {
            for folder in ["files", "files/a\nb"] {
                let dev = rooted(sdk);
                dev.install_app(FakeApp::new(P, 7));
                dev.put_file(&format!("{app}/{folder}/a"), b"1", 1);
                dev.tar_cannot_open(&format!("{app}/{folder}"));
                let result = || {
                    let tmp = tempfile::tempdir().unwrap();
                    let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
                    backup(&dev, P, &mut w, &mut |_| {})
                };
                let error = result().unwrap_err().to_string();
                assert!(error.contains("could not read any file"), "{sdk}: {error}");
                // What tar says is one line, also where a name has two.
                let named = format!("./{folder}").replace('\n', " ");
                assert!(error.contains(&named), "{sdk}: {error}");
                dev.put_file(&format!("{app}/shared_prefs/p.xml"), b"<map/>", 1);
                let stats = result().unwrap();
                assert_eq!((stats.files, stats.warnings.len()), (1, 1), "{stats:?}");
            }
        }
    }

    /// tar on Android 9 and 10 stops at a link to a name of 100 bytes or more.
    #[test]
    fn long_links_are_backed_up_from_every_android_version() {
        let app = format!("/data/data/{P}");
        let long = "t".repeat(300);
        let links = [
            ("files/link", long.clone()),
            ("files/a [1] link", format!("../{long}")),
            ("files/99", "t".repeat(99)),
            ("files/100", "t".repeat(100)),
            ("files/own", format!("{app}/{long}")),
            ("files/outside", format!("/data/app/{long}")),
            ("files/up", format!("../../{long}")),
            ("top", long.clone()),
            ("cache/link", long.clone()),
        ];
        let stored = |sdk: u32| {
            let dev = rooted(sdk);
            seed(&dev);
            for (path, target) in &links {
                dev.put_link(&format!("{app}/{path}"), target);
            }
            dev.put_link(&format!("/data/user_de/0/{P}/files/link"), &long);
            dev.put_file(&format!("{app}/files/z.txt"), b"after the links", 1);
            let tmp = tempfile::tempdir().unwrap();
            let (stats, parts) = backup_of(&dev, tmp.path());
            let mut entries = Vec::new();
            for part in &parts {
                let mut archive = open_part(tmp.path(), part, None).unwrap();
                for e in archive.entries().unwrap() {
                    let e = e.unwrap();
                    let path = e.path().unwrap().to_string_lossy().to_string();
                    let target = e
                        .link_name()
                        .unwrap()
                        .map(|t| t.to_string_lossy().to_string());
                    let h = e.header();
                    entries.push((path, target, h.mtime().unwrap(), h.mode().unwrap()));
                }
            }
            entries.sort();
            let mut warnings = stats.warnings;
            warnings.sort();
            (entries, warnings, stats.files)
        };
        let right = stored(30);
        let has = |path: &str| right.0.iter().any(|(p, ..)| p == path);
        for path in ["ce/files/link", "ce/files/own", "ce/top", "de/files/link"] {
            assert!(has(path), "{path}");
        }
        assert!(has("ce/files/z.txt") && !has("ce/cache/link") && !has("ce/files/up"));
        assert_eq!(right.1.len(), 2, "{:?}", right.1);
        for sdk in [28, 29] {
            assert_eq!(stored(sdk), right, "{sdk}");
        }
    }

    /// Nothing else may be left out with it, so the app fails, and says why.
    #[test]
    fn a_long_link_that_tar_cannot_leave_out_is_an_error_that_says_so() {
        let target = "t".repeat(100);
        let too_many = (0..400).map(|i| format!("{i}{}", "n".repeat(80)));
        for links in [vec!["li*nk".to_string()], too_many.collect()] {
            let dev = rooted(29);
            seed(&dev);
            for link in links {
                dev.put_link(&format!("/data/data/{P}/files/{link}"), &target);
            }
            let tmp = tempfile::tempdir().unwrap();
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let error = backup(&dev, P, &mut w, &mut |_| {}).unwrap_err();
            let error = error.to_string();
            assert!(error.contains("cannot store a link"), "{error}");
            assert!(error.contains(&target), "{error}");
        }
    }

    /// tar stores a target of up to 99 bytes itself.
    #[test]
    fn links_that_tar_can_store_take_no_room_from_longer_ones() {
        for sdk in [28, 29] {
            let dev = rooted(sdk);
            seed(&dev);
            let files = format!("/data/data/{P}/files");
            for i in 0..400 {
                let name = format!("{i}{}", "n".repeat(80));
                dev.put_link(&format!("{files}/{name}"), &"t".repeat(99));
            }
            // Its name needs more room than the others leave.
            let long = "z".repeat(200);
            dev.put_link(&format!("{files}/{long}"), &"t".repeat(100));
            let tmp = tempfile::tempdir().unwrap();
            let (_, parts) = backup_of(&dev, tmp.path());
            let names = names(tmp.path(), &parts);
            assert!(names.contains(&format!("ce/files/{long}")), "{sdk}");
            let short = names.iter().filter(|n| n.contains("nnn")).count();
            assert_eq!(short, 400, "{sdk}");
        }
    }

    /// adb before 35.0.1 ends with 0 when it loses the phone.
    #[test]
    fn a_phone_that_is_lost_while_it_lists_long_links_is_an_error() {
        for bytes in [0, 1, 40, 200] {
            let dev = rooted(29);
            seed(&dev);
            dev.put_link(&format!("/data/data/{P}/files/link"), &"t".repeat(300));
            dev.cut_next_answer_to(&format!("find /data/data/{P} -type l"), bytes, 0);
            let tmp = tempfile::tempdir().unwrap();
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let r = backup(&dev, P, &mut w, &mut |_| {});
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{bytes}: {r:?}");
        }
    }

    /// Without long links tar stores everything anyway.
    #[test]
    fn a_search_for_long_links_that_fails_matters_only_when_there_are_some() {
        for sdk in [28, 29] {
            let result = |target: &str, unreadable: &str| {
                let dev = rooted(sdk);
                seed(&dev);
                dev.put_link(&format!("/data/data/{P}/files/link"), target);
                dev.tar_cannot_open(&format!("/data/data/{P}/files/{unreadable}"));
                let looks = format!("find /data/data/{P} -type l");
                dev.fail_next(&looks, 1, "find: no memory\nfind: stopped\n");
                let tmp = tempfile::tempdir().unwrap();
                let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
                backup(&dev, P, &mut w, &mut |_| {})
            };
            let stats = result("hello.txt", "").unwrap();
            assert_eq!((stats.files, stats.warnings.len()), (4, 0), "{stats:?}");
            let error = result(&"t".repeat(100), "").unwrap_err().to_string();
            for part in ["cannot store a link", "find: no memory find: stopped"] {
                assert!(error.contains(part), "{sdk}: {error}");
            }
            // It is not to blame for other errors.
            let error = result("hello.txt", "hello.txt").unwrap_err().to_string();
            assert!(!error.contains("find: no memory"), "{sdk}: {error}");
        }
    }

    #[test]
    fn a_link_that_vanishes_while_it_is_read_is_not_mixed_up_with_the_next_one() {
        let files = format!("/data/data/{P}/files");
        for sdk in [28, 29] {
            let result = |next: &str| {
                let dev = rooted(sdk);
                seed(&dev);
                dev.put_link(&format!("{files}/a"), &"t".repeat(300));
                dev.link_vanishes_while_read(&format!("{files}/a"));
                // Long enough to be found, and tar could still store the shorter one.
                dev.put_link(&format!("{files}/b"), next);
                let tmp = tempfile::tempdir().unwrap();
                let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
                let stats = backup(&dev, P, &mut w, &mut |_| {})?;
                let mut links = Vec::new();
                for part in w.finish()? {
                    let mut archive = open_part(tmp.path(), &part, None)?;
                    for e in archive.entries()? {
                        let e = e?;
                        if let Some(target) = e.link_name()? {
                            links.push((e.path()?.into_owned(), target.into_owned()));
                        }
                    }
                }
                assert_eq!(stats.warnings, [""; 0], "{sdk}");
                Ok::<_, Error>(links)
            };
            let next = "n".repeat(99);
            let links = result(&next).unwrap();
            assert_eq!(links, [("ce/files/b".into(), next.into())], "{sdk}");
            let error = result(&"n".repeat(100)).unwrap_err().to_string();
            for part in ["cannot store a link", "find exit 1"] {
                assert!(error.contains(part), "{sdk}: {error}");
            }
        }
    }

    #[test]
    fn long_links_cost_newer_phones_no_command() {
        for (sdk, finds) in [(28, 2), (29, 2), (30, 0), (34, 0)] {
            let dev = rooted(sdk);
            seed(&dev);
            let tmp = tempfile::tempdir().unwrap();
            backup_of(&dev, tmp.path());
            let log = dev.log();
            let sent = log.iter().filter(|c| c.contains(" -type l ")).count();
            assert_eq!(sent, finds, "{sdk}: {log:?}");
        }
    }

    #[test]
    fn data_android_10_cannot_open_never_ends_up_as_other_data() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = rooted(29);
        seed(&dev);
        let big = format!("/data/data/{P}/files/a.db");
        dev.put_file(&big, &[1; 1_024], 1);
        dev.tar_cannot_open(&big);
        let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
        let error = backup(&dev, P, &mut w, &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(error.contains("files/a.db"), "{error}");
    }
}
