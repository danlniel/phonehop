//! Copies an app's APK files into the backup.

use crate::category::phone_tar;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::packages::{PackageDetails, PhoneApp};
use crate::format::AppRecord;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::{Error, Result};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ApkStats {
    pub files: u64,
    pub bytes: u64,
    /// File names in the order they went into the backup (`base.apk` first).
    pub names: Vec<String>,
    pub warnings: Vec<String>,
}

/// One `tar -c` of the app's APK folder, re-packed into the `apps/<key>/apk` series.
pub fn backup(
    dev: &dyn Device,
    app: &PhoneApp,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<ApkStats> {
    // A backup without a split could never be installed.
    if !app.unseen.is_empty() {
        let n = app.apks.len();
        return Err(Error::Phone(format!(
            "{}: only {n} of {} APK files could be looked at",
            app.package(),
            n + app.unseen.len()
        )));
    }
    let dir = app.apk_dir().ok_or_else(|| {
        Error::Format(format!(
            "{}: its APK files are not in one folder",
            app.package()
        ))
    })?;
    let names = app.apk_names();
    let cmd = Cmd::new("tar")
        .args(["-c", "-f", "-", "-C", dir.as_str()])
        .args(names.iter().cloned());
    let mut stats = ApkStats::default();
    let copied = phone_tar::copy(dev, &cmd, writer, progress, |entry| {
        let name = entry
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        let regular = matches!(
            entry.header().entry_type(),
            tar::EntryType::Regular | tar::EntryType::Continuous
        );
        if !regular || !names.contains(&name) {
            stats
                .warnings
                .push(format!("skipped unexpected entry {name}"));
            return Ok(None);
        }
        let size = entry.size();
        stats.files += 1;
        stats.bytes += size;
        stats.names.push(name.clone());
        Ok(Some(EntryMeta {
            path: name,
            mtime: entry.header().mtime().unwrap_or(0),
            mode: 0o644,
            kind: EntryKind::File { size },
        }))
    });
    let out = copied.end?;
    if out.code != 0 {
        return Err(Error::Command {
            cmd: cmd.render(),
            code: out.code,
            stderr: out.stderr,
        });
    }
    if stats.names.len() != names.len() {
        return Err(Error::Format(format!(
            "{}: only {} of {} APK files could be read",
            app.package(),
            stats.names.len(),
            names.len()
        )));
    }
    Ok(stats)
}

/// The manifest record of an app (APK names and sizes are updated from what was written).
pub fn record_for(app: &PhoneApp, details: &PackageDetails, key: String) -> AppRecord {
    AppRecord {
        package: app.package().to_string(),
        key,
        version_code: if details.version_code > 0 {
            details.version_code
        } else {
            app.listed.version_code
        },
        version_name: details.version_name.clone(),
        min_sdk: details.min_sdk,
        target_sdk: details.target_sdk,
        installer: app
            .listed
            .installer
            .clone()
            .or_else(|| details.installer.clone()),
        apks: app.apk_names(),
        apk_bytes: app.apk_bytes(),
        permissions: Vec::new(),
        data_bytes: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::apps::tests::backed_up;
    use crate::device::packages::list_apps;
    use crate::fake_phone::FakeDevice;
    use crate::format::part_reader::open_part;
    use crate::model::category::CategoryId;
    use crate::test_support::{chat, part_spec};

    /// `stat` could not look at a split: a backup without it could never be installed.
    #[test]
    fn an_apk_file_that_could_not_be_looked_at_fails_the_backup_of_the_app() {
        let tmp = tempfile::tempdir().unwrap();
        let src = FakeDevice::android(34);
        src.install_app(chat());
        let mut app = list_apps(&src).unwrap().remove(0);
        let split = app.apks.pop().unwrap();
        app.unseen.push(split.path);
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "apps/x/apk", CategoryId::Apps));
        let failed = backup(&src, &app, &mut w, &mut |_| {});
        assert_eq!(
            failed.map(|s| s.names).map_err(|e| e.to_string()),
            Err("com.example.chat: only 1 of 2 APK files could be looked at".into())
        );
    }

    #[test]
    fn backs_up_base_and_split_apks_and_records_the_app() {
        let tmp = tempfile::tempdir().unwrap();
        let (rec, parts) = backed_up(tmp.path());
        assert_eq!(parts[0].path, "apps/com.example.chat/apk.0001.tar.zst");
        let mut ar = open_part(tmp.path(), &parts[0], None).unwrap();
        let names: Vec<String> = ar
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["base.apk", "split_config.de.apk"]);
        assert_eq!(rec.version_code, 7);
        assert_eq!(rec.version_name, "1.7");
        assert_eq!(rec.installer.as_deref(), Some("com.android.vending"));
        assert_eq!(rec.apks, vec!["base.apk", "split_config.de.apk"]);
        assert!(
            rec.permissions.is_empty(),
            "permissions are added by the engine when picked"
        );
    }
}
