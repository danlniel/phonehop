//! Copies an app's data folders into the backup.

use std::io::Read;

use crate::category::app_data::{DataStats, KEEP, Location, entry_kind, force_stop, need_root};
use crate::counting_reader::Counting;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::parse::parse_ls;
use crate::device::root_shell::root_cmd;
use crate::format::part_writer::PartSeriesWriter;
use crate::format::safe_path::safe_rel_path;
use crate::format::tar_entry::{EntryKind, EntryMeta};
use crate::{Error, Result};

fn copy_location<R: Read>(
    src: R,
    loc: Location,
    writer: &mut PartSeriesWriter,
    stats: &mut DataStats,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let mut ar = tar::Archive::new(src);
    for entry in ar.entries()? {
        let mut e = entry?;
        let raw = e.path()?.to_string_lossy().to_string();
        let Ok(rel) = safe_rel_path(&raw) else {
            stats.warnings.push(format!("skipped unsafe path {raw}"));
            continue;
        };
        let Some(kind) = entry_kind(&e, &rel, &mut stats.warnings)? else {
            continue;
        };
        let size = match kind {
            EntryKind::File { size } => Some(size),
            _ => None,
        };
        let meta = EntryMeta {
            path: format!("{}/{rel}", loc.prefix()),
            mtime: e.header().mtime().unwrap_or(0),
            mode: e.header().mode().unwrap_or(0o600),
            kind,
        };
        writer.append(
            &meta,
            &mut Counting {
                inner: &mut e,
                progress: &mut *progress,
            },
        )?;
        if let Some(size) = size {
            stats.files += 1;
            stats.bytes += size;
        }
    }
    Ok(())
}

/// The app is force-stopped, then each existing location is read with one root `tar -c`.
pub fn backup_data(
    dev: &dyn Device,
    pkg: &str,
    writer: &mut PartSeriesWriter,
    progress: &mut dyn FnMut(u64),
) -> Result<DataStats> {
    need_root(dev)?;
    force_stop(dev, pkg)?;
    let sdk = dev.info().sdk;
    let mut stats = DataStats::default();
    for loc in Location::ALL {
        let folder = loc.folder(pkg, sdk);
        let ls = dev.run(&root_cmd("ls", &["-1a", &folder]))?;
        if ls.code != 0 {
            continue; // this app has no such folder
        }
        let names: Vec<String> = parse_ls(&ls.text())
            .into_iter()
            .filter(|n| !KEEP.contains(&n.as_str()))
            .map(|n| format!("./{n}"))
            .collect();
        if names.is_empty() {
            continue;
        }
        let cmd = Cmd::new("tar")
            .args(["-c", "-f", "-", "-C", folder.as_str()])
            .args(names)
            .root();
        let mut stream = dev.read_stream(&cmd)?;
        let copied = copy_location(&mut *stream, loc, writer, &mut stats, progress);
        let finished = stream.finish();
        match (copied, finished) {
            (_, Err(e @ Error::DeviceGone(_))) => return Err(e),
            (Err(e), _) | (Ok(()), Err(e)) => return Err(e),
            (Ok(()), Ok(out)) if out.code != 0 => stats.warnings.push(format!(
                "some {} files could not be read (tar exit {}): {}",
                loc.prefix(),
                out.code,
                out.stderr.trim()
            )),
            (Ok(()), Ok(_)) => {}
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use crate::category::app_data::tests::{backed_up, names};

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
}
