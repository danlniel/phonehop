//! Where the backups of iPhones are on this computer.

use std::io;
use std::path::{Path, PathBuf};

use crate::iphone::{Facts, is_backup};
use crate::{Error, Result};

/// One backup, with what anybody can read of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub folder: PathBuf,
    pub facts: Facts,
}

/// How many folders are looked into. Finder keeps one for each iPhone.
const MOST_FOLDERS: usize = 2000;

/// Where Finder, the Apple Devices app and iTunes keep them, also when nothing is there. Linux
/// has no such place: `idevicebackup2` is told a folder.
pub fn standard_folders() -> Vec<PathBuf> {
    let in_folder = |variable: &str, below: &str| {
        let folder = std::env::var_os(variable).filter(|v| !v.is_empty())?;
        Some(Path::new(&folder).join(below))
    };
    let all = if cfg!(target_os = "macos") {
        vec![in_folder(
            "HOME",
            "Library/Application Support/MobileSync/Backup",
        )]
    } else if cfg!(windows) {
        vec![
            in_folder("APPDATA", "Apple Computer/MobileSync/Backup"),
            in_folder("USERPROFILE", "Apple/MobileSync/Backup"),
        ]
    } else {
        Vec::new()
    };
    all.into_iter().flatten().collect()
}

/// A backup of iOS 9 or older has another list of files.
fn is_too_old(folder: &Path) -> bool {
    folder.join("Manifest.mbdb").is_file() && !folder.join("Manifest.db").is_file()
}

fn no_access(folder: &Path, e: &io::Error) -> Error {
    let problem = if cfg!(target_os = "macos") && e.kind() == io::ErrorKind::PermissionDenied {
        "macOS does not let this program look into it. Open System Settings > Privacy & Security > Full Disk Access, switch on the terminal that you use, and start it again. Or copy the folder of the backup to another place in Finder and use the copy.".to_string()
    } else {
        format!("it cannot be opened: {e}")
    };
    Error::File {
        path: folder.into(),
        problem,
    }
}

/// The backups in `folder`, the newest first: it is one itself, or the folders in it are.
pub fn backups_in(folder: &Path) -> Result<Vec<Found>> {
    if is_backup(folder) {
        let facts = Facts::read(folder)?;
        let folder = folder.into();
        return Ok(vec![Found { folder, facts }]);
    }
    if is_too_old(folder) {
        return Err(Error::File {
            path: folder.into(),
            problem: "this iPhone backup is from iOS 9 or older, which phonehop cannot read".into(),
        });
    }
    let entries = std::fs::read_dir(folder).map_err(|e| no_access(folder, &e))?;
    let folders = entries.flatten().map(|e| e.path()).take(MOST_FOLDERS);
    // One that is damaged does not hide the others.
    let mut found: Vec<Found> = folders
        .filter(|f| is_backup(f))
        .filter_map(|folder| {
            let facts = Facts::read(&folder).ok()?;
            Some(Found { folder, facts })
        })
        .collect();
    found.sort_by(|a, b| {
        let newest = b.facts.made_at.cmp(&a.facts.made_at);
        newest.then_with(|| a.folder.cmp(&b.folder))
    });
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iphone::test_backup::TestBackup;

    #[test]
    fn a_folder_is_a_backup_or_has_some() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        for folder in [&one, &two, &tmp.path().join("photos")] {
            std::fs::create_dir(folder).unwrap();
        }
        TestBackup::new().write(&one);
        TestBackup::new().password(Some("pw")).write(&two);
        let itself = backups_in(&one).unwrap();
        assert_eq!(itself.len(), 1);
        assert_eq!(
            (&itself[0].folder, itself[0].facts.encrypted),
            (&one, false)
        );
        let folders: Vec<PathBuf> = backups_in(tmp.path())
            .unwrap()
            .into_iter()
            .map(|f| f.folder)
            .collect();
        assert_eq!(folders, [one, two]);
        assert!(backups_in(&tmp.path().join("photos")).unwrap().is_empty());
        assert!(backups_in(&tmp.path().join("nothing")).is_err());
    }

    #[test]
    fn a_damaged_backup_does_not_hide_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let (good, bad) = (tmp.path().join("good"), tmp.path().join("bad"));
        for folder in [&good, &bad] {
            std::fs::create_dir(folder).unwrap();
            TestBackup::new().write(folder);
        }
        std::fs::write(bad.join("Manifest.plist"), b"bplist00 no").unwrap();
        assert_eq!(backups_in(tmp.path()).unwrap().len(), 1);
        assert!(backups_in(&bad).is_err());
    }

    #[test]
    fn a_backup_of_ios_9_says_that_it_is_too_old() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Manifest.mbdb"), b"mbdb").unwrap();
        std::fs::write(tmp.path().join("Manifest.plist"), b"").unwrap();
        let e = backups_in(tmp.path()).unwrap_err().to_string();
        assert!(e.contains("iOS 9 or older"), "{e}");
    }

    /// Root can look into everything.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_closed_says_what_to_do() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let closed = tmp.path().join("closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&closed).is_err() {
            let e = backups_in(&closed).unwrap_err().to_string();
            let says = match cfg!(target_os = "macos") {
                true => "Full Disk Access",
                false => "cannot be opened",
            };
            assert!(e.contains(says), "{e}");
        }
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}
