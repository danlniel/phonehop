//! Copies an app's APK files into the backup.

use std::io::Read;

use crate::counting_reader::Counting;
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

fn copy_apks<R: Read>(
    src: R,
    names: &[String],
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<ApkStats> {
    let mut stats = ApkStats::default();
    let mut ar = tar::Archive::new(src);
    for entry in ar.entries()? {
        let mut e = entry?;
        let name = e
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        let regular = matches!(
            e.header().entry_type(),
            tar::EntryType::Regular | tar::EntryType::Continuous
        );
        if !regular || !names.contains(&name) {
            stats
                .warnings
                .push(format!("skipped unexpected entry {name}"));
            continue;
        }
        let size = e.size();
        let meta = EntryMeta {
            path: name.clone(),
            mtime: e.header().mtime().unwrap_or(0),
            mode: 0o644,
            kind: EntryKind::File { size },
        };
        let mut counted = Counting {
            inner: &mut e,
            progress: &mut *progress,
        };
        writer.append(&meta, &mut counted)?;
        stats.files += 1;
        stats.bytes += size;
        stats.names.push(name);
    }
    Ok(stats)
}

/// One `tar -c` of the app's APK folder, re-packed into the `apps/<key>/apk` series.
pub fn backup_apks(
    dev: &dyn Device,
    app: &PhoneApp,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<ApkStats> {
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
    let mut stream = dev.read_stream(&cmd)?;
    let copied = copy_apks(&mut *stream, &names, writer, progress);
    let finished = stream.finish();
    match (copied, finished) {
        (_, Err(e @ Error::DeviceGone(_))) => Err(e),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
        (Ok(_), Ok(out)) if out.code != 0 => Err(Error::Command {
            cmd: cmd.render(),
            code: out.code,
            stderr: out.stderr,
        }),
        (Ok(stats), Ok(_)) if stats.names.len() != names.len() => Err(Error::Format(format!(
            "{}: only {} of {} APK files could be read",
            app.package(),
            stats.names.len(),
            names.len()
        ))),
        (Ok(stats), Ok(_)) => Ok(stats),
    }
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
    use crate::category::apps::tests::backed_up;
    use crate::format::part_reader::open_part;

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
