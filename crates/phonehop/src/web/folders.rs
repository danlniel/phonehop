//! Folders of this computer to pick from: a browser never tells a page the path of a folder.
//! Names of folders, and of files that may be of SMS Backup & Restore. A folder is looked into
//! when somebody opens it, and not before: macOS asks before a program may look into Documents or
//! a USB drive. A file is not opened at all: one on a cloud drive would be downloaded.

use std::fs::DirEntry;
use std::path::{Component, Path, PathBuf};

use phonehop_core::engine::describe;
use phonehop_core::iphone::{self, Facts, places as iphones};
use phonehop_core::sms_backup::has_a_name_of_the_app;

/// More are not shown, nor more files; a path can be typed.
const MAX_FOLDERS: usize = 500;

pub struct Listing {
    pub here: PathBuf,
    pub up: Option<PathBuf>,
    pub folders: Vec<Folder>,
    /// There are more than `MAX_FOLDERS`.
    pub more: bool,
    /// The last ones by name first: the app puts the date into the names.
    pub files: Vec<ListedFile>,
    pub more_files: bool,
    /// `here` is a backup itself.
    pub is_backup: bool,
    pub error: Option<String>,
}

pub struct Folder {
    pub name: String,
    pub path: PathBuf,
    /// It is a backup: the words for it.
    pub backup: Option<String>,
    /// It is a backup that cannot be chosen: the words for it, with the reason.
    pub unreadable: Option<String>,
}

/// A file that may be one of SMS Backup & Restore. Only its name was looked at.
pub struct ListedFile {
    pub name: String,
    pub path: PathBuf,
}

impl Listing {
    /// The app itself names its files so. All in one folder are read together.
    pub fn has_files_of_the_app(&self) -> bool {
        let starts = |name: &str, with: &str| {
            let start = name.get(..with.len());
            start.is_some_and(|s| s.eq_ignore_ascii_case(with))
        };
        let mut names = self.files.iter().map(|f| f.name.as_str());
        names.any(|n| starts(n, "sms") || starts(n, "calls"))
    }
}

fn has_header(dir: &Path) -> bool {
    dir.join("header.json").is_file()
}

/// Named as phonehop names a backup: only these are looked into.
fn named_like_a_backup(name: &str) -> bool {
    let rest = name.strip_prefix("phonehop_");
    rest.is_some_and(|r| r.contains("Z_"))
}

/// Named as Finder names the backup of an iPhone: by its number, and the time when a newer one
/// was made beside it. Only these are looked into.
fn named_like_an_iphone_backup(name: &str) -> bool {
    name.len() >= 25 && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn backup_words(name: &str, path: &Path) -> Option<String> {
    if named_like_a_backup(name) && has_header(path) {
        return Some(format!("{name} · backup"));
    }
    if named_like_an_iphone_backup(name) && iphone::is_backup(path) {
        let facts = Facts::read(path).ok()?;
        return Some(format!("{} · iPhone backup", describe(&facts)));
    }
    None
}

fn unreadable_words(name: &str, path: &Path) -> Option<String> {
    let of = named_like_an_iphone_backup(name).then(|| iphones::unreadable(path))??;
    let (iphone, why) = (describe(&of.facts), of.why.message());
    Some(format!("{iphone} · iPhone backup · {why}"))
}

/// Finder's folder may be closed to this program: then macOS wants a switch in its settings.
fn why_not(dir: &Path, e: &std::io::Error) -> String {
    let mut of_iphones = iphones::standard_folders().into_iter();
    if of_iphones.any(|f| dir.starts_with(f)) {
        if let Err(e) = iphones::backups_in(dir) {
            return e.to_string();
        }
    }
    format!("This folder cannot be opened: {e}")
}

/// The whole path of a folder, so that one up is the folder above it. Where `..` leads after a
/// link, only the system knows.
fn whole(dir: &Path) -> std::io::Result<PathBuf> {
    let path = std::path::absolute(dir)?;
    if path.components().any(|c| c == Component::ParentDir) {
        return path.canonicalize();
    }
    Ok(path)
}

/// Hidden by a mark on the folder, not by its name: `AppData` on Windows, `Library` on macOS.
fn marked_hidden(entry: &DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        let hidden = |m: std::fs::Metadata| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
        entry.metadata().is_ok_and(hidden)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const UF_HIDDEN: u32 = 0x8000;
        entry
            .metadata()
            .is_ok_and(|m| m.st_flags() & UF_HIDDEN != 0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = entry;
        false
    }
}

pub fn list(dir: &Path) -> Listing {
    let mut listing = Listing {
        here: dir.to_path_buf(),
        up: None,
        folders: Vec::new(),
        more: false,
        files: Vec::new(),
        more_files: false,
        is_backup: false,
        error: None,
    };
    let entries = whole(dir).and_then(|dir| {
        listing.up = dir.parent().map(Path::to_path_buf);
        listing.is_backup = has_header(&dir) || iphone::is_backup(&dir);
        listing.here = dir;
        std::fs::read_dir(&listing.here)
    });
    let entries = match entries {
        Ok(entries) => entries,
        Err(e) => {
            listing.error = Some(why_not(&listing.here, &e));
            return listing;
        }
    };
    let (mut names, mut files) = (Vec::new(), Vec::new());
    for e in entries.flatten().filter(|e| !marked_hidden(e)) {
        // A name that is no text cannot be sent to a page and back.
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || name.starts_with('$') {
            continue;
        }
        // Through links too: a home folder's Documents can be one.
        let kind = match e.file_type() {
            Ok(t) if t.is_symlink() => std::fs::metadata(e.path()).map(|m| m.file_type()),
            t => t,
        };
        match kind {
            Ok(t) if t.is_dir() => names.push(name),
            Ok(t) if t.is_file() && has_a_name_of_the_app(&name) => files.push(name),
            _ => {}
        }
    }
    let by_name = |n: &String| (n.to_lowercase(), n.clone());
    files.sort_by_key(|n| std::cmp::Reverse(by_name(n)));
    listing.more_files = files.len() > MAX_FOLDERS;
    files.truncate(MAX_FOLDERS);
    let file = |name: String| ListedFile {
        path: listing.here.join(&name),
        name,
    };
    listing.files = files.into_iter().map(file).collect();
    names.sort_by_key(by_name);
    listing.more = names.len() > MAX_FOLDERS;
    names.truncate(MAX_FOLDERS);
    let folder = |name: String| {
        let path = listing.here.join(&name);
        Folder {
            backup: backup_words(&name, &path),
            unreadable: unreadable_words(&name, &path),
            name,
            path,
        }
    };
    listing.folders = names.into_iter().map(folder).collect();
    listing
}

/// Where somebody may want to begin: home, the terminal's folder, connected drives.
pub fn places() -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut add = |name: String, path: PathBuf| {
        if path.is_dir() && !found.iter().any(|(_, p)| *p == path) {
            found.push((name, path));
        }
    };
    if let Some(home) = std::env::home_dir().filter(|h| h.is_absolute()) {
        add("Home".into(), home);
    }
    for folder in iphones::standard_folders() {
        add("iPhone backups".into(), folder);
    }
    if let Ok(here) = std::env::current_dir() {
        add("The terminal's folder".into(), here);
    }
    if cfg!(windows) {
        for letter in 'C'..='Z' {
            add(
                format!("Drive {letter}:"),
                PathBuf::from(format!("{letter}:\\")),
            );
        }
        return found;
    }
    let user = std::env::var("USER").unwrap_or_default();
    let mounts = match cfg!(target_os = "macos") {
        true => vec![PathBuf::from("/Volumes")],
        false => vec![
            Path::new("/run/media").join(&user),
            Path::new("/media").join(&user),
            PathBuf::from("/mnt"),
        ],
    };
    for drive in mounts.iter().flat_map(|m| list(m).folders) {
        add(drive.name, drive.path);
    }
    found
}

#[cfg(test)]
pub fn sample() -> Listing {
    let folder = |name: &str, backup: bool| Folder {
        name: name.into(),
        path: format!("/home/me/{name}").into(),
        backup: backup.then(|| format!("{name} · backup")),
        unreadable: None,
    };
    Listing {
        here: "/home/me".into(),
        up: Some("/home".into()),
        folders: vec![
            folder("Documents", false),
            folder("phonehop_20261221-143000Z_Pixel-7", true),
        ],
        more: false,
        files: Vec::new(),
        more_files: false,
        is_backup: false,
        error: None,
    }
}

/// A folder where somebody put the files of the app.
#[cfg(test)]
pub fn sample_with_files() -> Listing {
    let file = |name: &str| ListedFile {
        name: name.into(),
        path: format!("/home/me/Backups/{name}").into(),
    };
    Listing {
        here: "/home/me/Backups".into(),
        up: Some("/home/me".into()),
        folders: Vec::new(),
        files: vec![
            file("sms-20260101020000.xml"),
            file("calls-20260101020000.xml"),
        ],
        ..sample()
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn names(l: &Listing) -> Vec<(&str, bool)> {
        l.folders
            .iter()
            .map(|f| (f.name.as_str(), f.backup.is_some()))
            .collect()
    }

    const BACKUP: &str = "phonehop_20261221-143000Z_Pixel-7";

    #[test]
    fn folders_only_and_backups_are_marked() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in [
            "b",
            "A",
            ".hidden",
            BACKUP,
            "phonehop_20261221-143000Z_empty",
            "other",
        ] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        std::fs::write(tmp.path().join("photo.jpg"), "x").unwrap();
        std::fs::write(tmp.path().join(BACKUP).join("header.json"), "{}").unwrap();
        // Not named like a backup: not looked into.
        std::fs::write(tmp.path().join("other/header.json"), "{}").unwrap();
        let l = list(tmp.path());
        assert_eq!(
            names(&l),
            [
                ("A", false),
                ("b", false),
                ("other", false),
                ("phonehop_20261221-143000Z_empty", false),
                (BACKUP, true),
            ]
        );
        assert_eq!(l.up.as_deref(), tmp.path().parent());
        assert!(!l.more && !l.is_backup && l.error.is_none());
        assert!(list(&tmp.path().join(BACKUP)).is_backup);
    }

    /// Finder names the folder after the number of the iPhone, which tells nobody anything.
    #[test]
    fn the_backup_of_an_iphone_is_named_by_what_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let of = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            phonehop_core::iphone::made_up::iphone(1, 0).write(&dir);
            dir
        };
        let new = of("00008030-001A2B3C4D5E802E");
        of("1234567890abcdef1234567890abcdef12345678-20261229-080000");
        // Not named like one: not looked into.
        of("other");
        let l = list(tmp.path());
        let label = "iPhone 8 · iOS 18.5 · 2026-12-29T08:00:00Z · iPhone backup";
        let labels: Vec<_> = l.folders.iter().map(|f| f.backup.as_deref()).collect();
        assert_eq!(labels, [Some(label), Some(label), None]);
        assert!(!l.is_backup && list(&new).is_backup);
    }

    /// Its folder has a name that tells nobody anything, so it would only seem to be missing.
    #[test]
    fn a_backup_that_cannot_be_read_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let of = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            phonehop_core::iphone::made_up::iphone(1, 0).write(&dir);
            dir
        };
        let damaged = of("00008030-001A2B3C4D5E802E");
        std::fs::write(damaged.join("Manifest.plist"), "no").unwrap();
        let old = of("1234567890abcdef1234567890abcdef12345678");
        std::fs::rename(old.join("Manifest.db"), old.join("Manifest.mbdb")).unwrap();
        of("1234567890abcdef1234567890abcdef12345679");
        let l = list(tmp.path());
        let labels: Vec<_> = l.folders.iter().map(|f| f.unreadable.as_deref()).collect();
        let iphone = "iPhone 8 · 2026-12-29T08:00:00Z · iPhone backup";
        assert_eq!(
            labels,
            [
                Some(format!("{iphone} · damaged").as_str()),
                Some(
                    format!("{iphone} · from iOS 9 or older, which phonehop cannot read").as_str()
                ),
                None
            ]
        );
        assert_eq!(
            names(&l).iter().filter(|(_, is_backup)| *is_backup).count(),
            1
        );
    }

    #[test]
    fn a_folder_that_cannot_be_read_says_why_and_has_a_way_back() {
        let tmp = tempfile::tempdir().unwrap();
        let l = list(&tmp.path().join("gone"));
        assert!(l.error.is_some() && l.folders.is_empty());
        assert_eq!(l.up.as_deref(), Some(tmp.path()));
    }

    /// A press says which folder: whatever it says, the page gets names of folders or an error,
    /// and at once.
    #[test]
    fn what_is_no_folder_is_not_opened() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("photo.jpg"), "x").unwrap();
        let mut bad = vec![tmp.path().join("photo.jpg"), "".into(), "a\0b".into()];
        if cfg!(unix) {
            let pipe = tmp.path().join("pipe");
            assert!(
                Command::new("mkfifo")
                    .arg(&pipe)
                    .status()
                    .unwrap()
                    .success()
            );
            bad.extend([pipe, "/dev/null".into()]);
        }
        for path in bad {
            let l = list(&path);
            assert!(
                l.error.is_some() && l.folders.is_empty() && !l.is_backup,
                "{path:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_followed_to_folders_only() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        std::fs::create_dir(at("real")).unwrap();
        std::fs::write(at("photo.jpg"), "x").unwrap();
        for (to, name) in [
            ("real", "to a folder"),
            ("photo.jpg", "to a file"),
            ("gone", "to nothing"),
            ("loop", "loop"),
        ] {
            symlink(at(to), at(name)).unwrap();
        }
        let l = list(tmp.path());
        assert_eq!(names(&l), [("real", false), ("to a folder", false)]);
        assert!(list(&at("loop")).error.is_some());

        std::fs::set_permissions(at("real"), PermissionsExt::from_mode(0o000)).unwrap();
        let l = list(&at("real"));
        // Root may read everything.
        if std::fs::read_dir(at("real")).is_err() {
            let error = l.error.unwrap();
            assert!(!error.contains("real"), "{error}");
        }
        std::fs::set_permissions(at("real"), PermissionsExt::from_mode(0o700)).unwrap();
    }

    /// What is shown is where it is, and one folder up is the folder above it.
    #[test]
    fn a_path_is_made_whole() {
        let here = std::env::current_dir().unwrap();
        let l = list(Path::new("src"));
        assert_eq!((l.here, l.up), (here.join("src"), Some(here)));

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        let l = list(&tmp.path().join("a/b/../../a/.."));
        assert_eq!(names(&l), [("a", false)]);
        let dots = |p: &Path| p.components().any(|c| c.as_os_str() == "..");
        assert!(!dots(&l.here), "{:?}", l.here);
        assert_eq!(l.here.file_name(), tmp.path().file_name());
        assert_eq!(l.up.as_deref(), l.here.parent());
        assert!(!dots(&l.folders[0].path));
        // Nothing can be above what is not there.
        let l = list(&tmp.path().join("gone/../.."));
        assert!(cfg!(windows) || (l.error.is_some() && l.up.is_none()));
    }

    /// As in the Finder and in the Explorer.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn what_the_system_hides_is_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["shown", "secret"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        let (program, how) = match cfg!(windows) {
            true => ("attrib", "+h"),
            false => ("/usr/bin/chflags", "hidden"),
        };
        let mut hide = Command::new(program);
        hide.arg(how).arg(tmp.path().join("secret"));
        assert!(hide.status().unwrap().success());
        assert_eq!(names(&list(tmp.path())), [("shown", false)]);
    }

    fn files(l: &Listing) -> Vec<&str> {
        l.files.iter().map(|f| f.name.as_str()).collect()
    }

    /// By their names alone, the newest first: a look into one on a cloud drive would download it.
    #[test]
    fn files_that_may_be_of_the_app_are_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        for name in [
            "sms-2.xml",
            "sms-1.xml.zip",
            "Calls-1.XML",
            "notes.xml",
            "photo.jpg",
            ".sms-3.xml",
        ] {
            std::fs::write(at(name), "no file of the app").unwrap();
        }
        std::fs::create_dir(at("sms.xml")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            // Nobody may read it, and it is listed: nothing was opened.
            std::fs::set_permissions(at("sms-2.xml"), PermissionsExt::from_mode(0o000)).unwrap();
            // Opening a pipe would wait for somebody who writes to it.
            let pipe = Command::new("mkfifo").arg(at("sms-9.xml")).status();
            assert!(pipe.unwrap().success());
            symlink(at("gone"), at("sms-8.xml")).unwrap();
        }
        let l = list(tmp.path());
        assert_eq!(
            files(&l),
            ["sms-2.xml", "sms-1.xml.zip", "notes.xml", "Calls-1.XML"]
        );
        assert_eq!(l.files[0].path, l.here.join("sms-2.xml"));
        assert_eq!(names(&l), [("sms.xml", false)]);
        assert!(l.has_files_of_the_app() && !l.more_files);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_is_listed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("real.txt"), "x").unwrap();
        std::os::unix::fs::symlink("real.txt", tmp.path().join("sms.xml")).unwrap();
        assert_eq!(files(&list(tmp.path())), ["sms.xml"]);
    }

    /// The app names its files so. Others can still be chosen one by one.
    #[test]
    fn only_names_of_the_app_are_offered_together() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, offered) in [("notes.xml", false), ("é.xml", false), ("CALLS.xml", true)] {
            std::fs::write(tmp.path().join(name), "x").unwrap();
            assert_eq!(list(tmp.path()).has_files_of_the_app(), offered, "{name}");
        }
    }

    #[test]
    fn a_folder_with_hundreds_of_files_is_cut() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..=MAX_FOLDERS {
            std::fs::write(tmp.path().join(format!("sms-{i:04}.xml")), "x").unwrap();
        }
        let l = list(tmp.path());
        assert!(l.more_files && !l.more);
        assert_eq!(l.files.len(), MAX_FOLDERS);
        assert_eq!(l.files[0].name, "sms-0500.xml", "the newest are there");
    }

    #[test]
    fn a_huge_folder_is_cut() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..=MAX_FOLDERS {
            std::fs::create_dir(tmp.path().join(format!("{i:04}"))).unwrap();
        }
        let l = list(tmp.path());
        assert!(l.more);
        assert_eq!(l.folders.len(), MAX_FOLDERS);
    }

    #[test]
    fn places_are_whole_paths_that_exist() {
        let places = places();
        assert!(!places.is_empty());
        assert!(
            places.iter().all(|(_, p)| p.is_absolute() && p.is_dir()),
            "{places:?}"
        );
    }
}
