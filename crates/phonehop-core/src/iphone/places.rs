//! Where the backups of iPhones are on this computer.

use std::cmp::Reverse;
use std::fs::DirEntry;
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

/// Why a backup cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Its list of files is another one.
    TooOld,
    Damaged,
}

impl Why {
    pub fn message(self) -> &'static str {
        match self {
            Why::TooOld => "from iOS 9 or older, which phonehop cannot read",
            Why::Damaged => "damaged",
        }
    }
}

/// A backup that cannot be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub folder: PathBuf,
    /// What the computer wrote beside it, so that people know which iPhone it is of.
    pub facts: Facts,
    pub why: Why,
}

/// The backups in a folder, the newest first.
#[derive(Debug, Default)]
pub struct Search {
    pub found: Vec<Found>,
    pub unreadable: Vec<Unreadable>,
    /// There are more folders than phonehop looks into.
    pub more: bool,
}

/// How many folders are looked into. Finder keeps one for each iPhone.
const MOST_FOLDERS: usize = 2000;

/// Said when there are more.
pub const MORE_FOLDERS: &str =
    "More than 2,000 folders are here. phonehop searched 2,000 of them and not the rest.";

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

/// None: `folder` is no backup of an iPhone, or it is one that can be read.
pub fn unreadable(folder: &Path) -> Option<Unreadable> {
    let has = |name: &str| folder.join(name).is_file();
    let why = match (has("Manifest.db"), has("Manifest.plist")) {
        (true, true) if Facts::read(folder).is_ok() => return None,
        (true, true) => Why::Damaged,
        // Other programs have a file with one of these names, too.
        _ if !has("Info.plist") && !has("Status.plist") => return None,
        (false, _) if has("Manifest.mbdb") => Why::TooOld,
        (false, false) => return None,
        _ => Why::Damaged,
    };
    Some(Unreadable {
        folder: folder.into(),
        facts: Facts::beside(folder),
        why,
    })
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

/// The backups in `folder`: it is one itself, or the folders in it are.
pub fn backups_in(folder: &Path) -> Result<Search> {
    search(folder, MOST_FOLDERS)
}

fn search(folder: &Path, most: usize) -> Result<Search> {
    let mut all = Search::default();
    if is_backup(folder) {
        let facts = Facts::read(folder)?;
        let folder = folder.into();
        all.found.push(Found { folder, facts });
        return Ok(all);
    }
    let itself = unreadable(folder);
    let cannot = |why: Why| Error::File {
        path: folder.into(),
        problem: match why {
            Why::TooOld => format!("this iPhone backup is {}", why.message()),
            Why::Damaged => {
                "this iPhone backup is damaged: its list of files is not complete".into()
            }
        },
    };
    if let Some(Unreadable {
        why: Why::TooOld, ..
    }) = itself
    {
        return Err(cannot(Why::TooOld));
    }
    let entries = std::fs::read_dir(folder).map_err(|e| no_access(folder, &e))?;
    let is_folder = |e: &DirEntry| match e.file_type() {
        Ok(t) => t.is_dir() || t.is_symlink(),
        Err(_) => false,
    };
    let mut folders = entries.flatten().filter(is_folder).map(|e| e.path());
    for folder in folders.by_ref().take(most) {
        // Whatever is wrong with one, the search goes on.
        match is_backup(&folder).then(|| Facts::read(&folder)) {
            Some(Ok(facts)) => all.found.push(Found { folder, facts }),
            _ => all.unreadable.extend(unreadable(&folder)),
        }
    }
    all.more = folders.next().is_some();
    if let (Some(itself), true, true) = (itself, all.found.is_empty(), all.unreadable.is_empty()) {
        return Err(cannot(itself.why));
    }
    let newest = |facts: &Facts, folder: &Path| (Reverse(facts.made_at), folder.to_path_buf());
    all.found.sort_by_key(|f| newest(&f.facts, &f.folder));
    all.unreadable.sort_by_key(|u| newest(&u.facts, &u.folder));
    Ok(all)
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
        let itself = backups_in(&one).unwrap().found;
        assert_eq!(itself.len(), 1);
        assert_eq!(
            (&itself[0].folder, itself[0].facts.encrypted),
            (&one, false)
        );
        let all = backups_in(tmp.path()).unwrap();
        assert!(all.unreadable.is_empty() && !all.more);
        let folders: Vec<PathBuf> = all.found.into_iter().map(|f| f.folder).collect();
        assert_eq!(folders, [one, two]);
        let none = backups_in(&tmp.path().join("photos")).unwrap();
        assert!(none.found.is_empty() && none.unreadable.is_empty());
        assert!(backups_in(&tmp.path().join("nothing")).is_err());
    }

    /// Neither hides the others, and neither is passed over: somebody may look for just that one.
    #[test]
    fn backups_that_cannot_be_read_are_listed_with_the_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let of = |name: &str| {
            let folder = tmp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            TestBackup::new().write(&folder);
            folder
        };
        let (good, damaged, half, old) = (of("good"), of("damaged"), of("half"), of("old"));
        std::fs::write(damaged.join("Manifest.plist"), b"bplist00 no").unwrap();
        std::fs::remove_file(half.join("Manifest.db")).unwrap();
        std::fs::remove_file(old.join("Manifest.db")).unwrap();
        std::fs::write(old.join("Manifest.mbdb"), b"mbdb").unwrap();
        let all = backups_in(tmp.path()).unwrap();
        assert_eq!(all.found.len(), 1);
        assert_eq!(all.found[0].folder, good);
        let unreadable = all.unreadable.iter();
        let unreadable: Vec<_> = unreadable.map(|u| (&u.folder, u.why.message())).collect();
        let too_old = "from iOS 9 or older, which phonehop cannot read";
        assert_eq!(
            unreadable,
            [(&damaged, "damaged"), (&half, "damaged"), (&old, too_old)]
        );
        // What the computer wrote beside it still says which iPhone it is.
        assert!(all.unreadable.iter().all(|u| u.facts.model == "iPhone 8"));
        let other = tmp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        for name in ["Manifest.db", "Manifest.mbdb"] {
            std::fs::write(other.join(name), b"of another program").unwrap();
            assert_eq!(super::unreadable(&other), None, "{name}");
            std::fs::remove_file(other.join(name)).unwrap();
        }
        for folder in [&damaged, &half] {
            let e = backups_in(folder).unwrap_err().to_string();
            assert!(e.contains("damaged"), "{e}");
        }
    }

    /// A copy that broke off can lack the files that the computer writes beside the two lists. The
    /// good one is found all the same.
    #[test]
    fn a_damaged_backup_hides_no_other_whatever_it_lacks() {
        let tmp = tempfile::tempdir().unwrap();
        let [good, hurt] = ["good", "hurt"].map(|name| {
            let folder = tmp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            TestBackup::new().write(&folder);
            folder
        });
        std::fs::write(hurt.join("Manifest.plist"), b"bplist00 no").unwrap();
        for lacks in ["Info.plist", "Status.plist"] {
            std::fs::remove_file(hurt.join(lacks)).unwrap();
            let all = backups_in(tmp.path()).unwrap();
            let found: Vec<_> = all.found.iter().map(|f| &f.folder).collect();
            assert_eq!(found, [&good], "without {lacks}");
            let unreadable: Vec<_> = all.unreadable.iter().map(|u| (&u.folder, u.why)).collect();
            assert_eq!(unreadable, [(&hurt, Why::Damaged)], "without {lacks}");
        }
    }

    /// Only folders count: photos beside the backups do not use up the limit.
    #[test]
    fn a_huge_folder_says_that_the_rest_was_not_searched() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..4 {
            std::fs::create_dir(tmp.path().join(format!("{i}"))).unwrap();
            for j in 0..5 {
                std::fs::write(tmp.path().join(format!("{i}-{j}.jpg")), b"x").unwrap();
            }
        }
        assert!(!search(tmp.path(), 4).unwrap().more);
        assert!(search(tmp.path(), 3).unwrap().more);
        assert!(!backups_in(tmp.path()).unwrap().more);
    }

    #[test]
    fn a_backup_of_ios_9_says_that_it_is_too_old() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Manifest.mbdb"), b"mbdb").unwrap();
        std::fs::write(tmp.path().join("Manifest.plist"), b"").unwrap();
        std::fs::write(tmp.path().join("Info.plist"), b"").unwrap();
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
