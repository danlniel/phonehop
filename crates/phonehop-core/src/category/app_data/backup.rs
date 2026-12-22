//! Copies an app's data folders into the backup.

use crate::Result;
use crate::category::app_data::{
    DataFolder, DataStats, NEVER_TOUCHED, cannot_list, force_stop, list_folder, need_root,
};
use crate::category::phone_tar;
use crate::device::cmd::Cmd;
use crate::device::{Device, STORAGE_ROOT};
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::EntryMeta;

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
            .filter(|n| !NEVER_TOUCHED.contains(&n.as_str()))
            .map(|n| format!("./{n}"))
            .collect();
        if names.is_empty() {
            continue;
        }
        let cmd = Cmd::new("tar")
            .args(["-c", "-f", "-", "-C", folder.as_str()])
            .args(names)
            .root();
        let (out, _) = phone_tar::copy(dev, &cmd, writer, progress, |entry| {
            let raw = entry.path()?.to_string_lossy().to_string();
            let Ok(rel) = safe_rel_path(&raw) else {
                stats.warnings.push(format!("skipped unsafe path {raw}"));
                return Ok(None);
            };
            let Some(kind) = phone_tar::entry_kind(entry, &rel, &mut stats.warnings)? else {
                return Ok(None);
            };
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
        })?;
        if out.code != 0 {
            stats.warnings.push(format!(
                "some {} files could not be read (tar exit {}): {}",
                loc.prefix(),
                out.code,
                out.stderr.trim()
            ));
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use crate::category::app_data::backup;
    use crate::category::app_data::tests::{P, backed_up, backup_of, names, rooted, seed, writer};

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
            d.fail_next(&format!("ls -1a /data/data/{P}"), code, why);
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let err = backup(&d, P, &mut w, &mut |_| {}).unwrap_err().to_string();
            assert!(err.contains(why) && err.contains("/data/data/"), "{err}");
        }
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
                &format!("ls -1a {folder}"),
                1,
                &format!("ls: {folder}: No such file or directory"),
            );
            let (stats, _) = backup_of(&d, tmp.path());
            assert!(stats.files >= 2 && stats.warnings.is_empty(), "{stats:?}");

            let tmp = tempfile::tempdir().unwrap();
            d.fail_next(
                &format!("ls -1a {folder}"),
                1,
                &format!("ls: {folder}: Permission denied"),
            );
            let mut w = writer(tmp.path(), &format!("apps/{P}/data"));
            let err = backup(&d, P, &mut w, &mut |_| {}).unwrap_err().to_string();
            assert!(err.contains("Permission denied"), "{folder}: {err}");
        }
    }
}
