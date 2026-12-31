//! The folder that an export writes: names that every system takes, and no file over another.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::atomic_file::AtomicFile;
use crate::model::storage_name::storage_key;
use crate::{Error, Result, private};

/// Drives take 255 bytes. A number and `.partial` still have to fit.
const LONGEST: usize = 230;
/// A name that a drive refused is tried once more with at most this many bytes: eCryptfs, in
/// some encrypted folders of a NAS, takes 143.
const SHORTER: usize = 100;
/// A longer one is no ending, but a name with a dot in it.
const LONGEST_ENDING: usize = 16;

/// What an export wrote of one item.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Exported {
    /// Files, or contacts, calls, events and messages.
    pub count: u64,
    pub bytes: u64,
    /// The parts of the backup that are damaged: what they held is missing.
    pub damaged: Vec<String>,
    /// Files that this drive does not take, because they are too large.
    pub failed: Vec<String>,
    /// Files with a name or a path that this drive does not take.
    pub refused: Vec<String>,
    /// Photos that the backup of an iPhone lists but does not hold whole.
    pub unread: Vec<String>,
    pub warnings: Vec<String>,
}

/// One file or folder name that Windows, macOS and Linux take.
pub fn safe_name(raw: &str) -> String {
    // The marks that turn the reading direction can hide an ending such as `.exe`.
    let bad = |c: char| {
        c.is_control()
            || "<>:\"/\\|?*".contains(c)
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let clean: String = raw.nfc().map(|c| if bad(c) { '_' } else { c }).collect();
    let mut name = shortened(&clean, LONGEST);
    while name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    if name.to_ascii_lowercase().ends_with(".partial") || name.is_empty() {
        name.push('_');
    }
    if is_device(&name) {
        name.insert(0, '_');
    }
    name
}

/// The name to try when a drive refused `name`: `_` for every character that is not plain
/// ASCII, and short. The drive does not say whether a character or the length was wrong.
fn plain_name(name: &str) -> String {
    let plain = |c: char| if c.is_ascii() { c } else { '_' };
    let plain = safe_name(&name.chars().map(plain).collect::<String>());
    safe_name(&shortened(&plain, SHORTER))
}

/// The name to try when a drive refused the plain one, too: one that phonehop makes up. It keeps
/// a plain ending, so that the file still opens.
fn made_up_name(name: &str, is_folder: bool) -> String {
    let ending = split_ending(name).1;
    let plain = ending.chars().skip(1).all(|c| c.is_ascii_alphanumeric());
    match (is_folder, plain) {
        (true, _) => "folder".into(),
        (false, true) => format!("file{ending}"),
        (false, false) => "file".into(),
    }
}

/// `("a", ".jpg")`. A name without an ending has an empty one.
pub(crate) fn split_ending(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= LONGEST_ENDING => name.split_at(at),
        _ => (name, ""),
    }
}

/// At most so many bytes of it. It keeps its ending.
pub fn shortened(name: &str, longest: usize) -> String {
    if name.len() <= longest {
        return name.into();
    }
    let (stem, ending) = split_ending(name);
    let mut end = longest - ending.len();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ending}", &stem[..end])
}

/// `CON`, `nul.txt`, `COM1`: Windows takes them for devices.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let number = stem.strip_prefix("COM").or(stem.strip_prefix("LPT"));
    number.is_some_and(|n| {
        n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c))
    })
}

fn numbered(name: &str, n: u32) -> String {
    if n == 1 {
        return name.into();
    }
    let (stem, ending) = split_ending(name);
    format!("{stem} ({n}){ending}")
}

/// The path of `name` in `folder`; the export itself is `""`.
fn within(folder: &str, name: &str) -> String {
    match folder {
        "" => name.into(),
        folder => format!("{folder}/{name}"),
    }
}

pub struct ExportDir {
    root: PathBuf,
    /// What is in it, by how the loosest drive compares names: the path it got, and whether it
    /// is a folder.
    names: HashMap<String, (String, bool)>,
    /// The first number of a name that can be free, and the folder that it stands for. Nothing
    /// leaves `names`, so nobody has to count from 1 again.
    next: HashMap<String, u32>,
    folders: HashMap<String, String>,
    /// `Photos`, `Calls.html`: what lies directly in it and has at least one whole file.
    filled: HashSet<String>,
    undated: u64,
    renamed: Vec<String>,
}

/// A file that is still being written. Unless it is finished, it is removed.
pub struct OpenFile {
    out: BufWriter<AtomicFile>,
    path: String,
}

impl OpenFile {
    /// Its path in the export, once it is finished.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl Write for OpenFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.out.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl ExportDir {
    /// The folder that exports go into, made if it is missing.
    pub fn make_parent(parent: &Path) -> Result<()> {
        let problem = |problem: String| Error::File {
            path: parent.to_path_buf(),
            problem,
        };
        if parent.exists() && !parent.is_dir() {
            return Err(problem(
                "this is a file, not a folder: an export goes into a folder".into(),
            ));
        }
        fs::create_dir_all(parent).map_err(|e| problem(format!("could not make this folder: {e}")))
    }

    /// A new folder in `parent`: `name`, or `name-2` when that is there.
    pub fn create(parent: &Path, name: &str) -> Result<ExportDir> {
        let name = safe_name(name);
        let mut n = 1;
        loop {
            let root = match n {
                1 => parent.join(&name),
                n => parent.join(format!("{name}-{n}")),
            };
            match private::create_dir(&root) {
                Ok(()) => {
                    return Ok(ExportDir {
                        root,
                        names: HashMap::new(),
                        next: HashMap::new(),
                        folders: HashMap::new(),
                        filled: HashSet::new(),
                        undated: 0,
                        renamed: Vec::new(),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                Err(e) => {
                    return Err(Error::File {
                        path: root,
                        problem: format!("could not make the folder of the export: {e}"),
                    });
                }
            }
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether something was written as `name` or into the folder `name`.
    pub fn has(&self, name: &str) -> bool {
        self.filled.contains(name)
    }

    /// How many files have today's date, because the drive did not take theirs.
    pub fn undated(&self) -> u64 {
        self.undated
    }

    /// The names that this drive did not take, and those they got: `Photos/a?.jpg → a_.jpg`.
    pub fn renamed(&self) -> &[String] {
        &self.renamed
    }

    /// Whether nothing can be written any more: the drive turned read-only, or the folder lost its
    /// permissions. Reading the backup and a single file can give the same errors, so this tries
    /// to begin a file.
    pub fn unwritable(&self, e: &Error) -> bool {
        let kinds = [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::ReadOnlyFilesystem,
        ];
        matches!(e, Error::Io(e) if kinds.contains(&e.kind()))
            && AtomicFile::create(&self.root.join("phonehop")).is_err()
    }

    /// Whether an error is about the name of a file. A drive that is gone takes no name at all,
    /// and neither does one that cannot be written to any more.
    pub fn refused(&self, e: &Error) -> bool {
        matches!(e, Error::Io(_)) && !e.ends_job() && !self.unwritable(e) && self.root.is_dir()
    }

    /// Name by name: Windows does not take `/` in every kind of path.
    fn on_disk(&self, path: &str) -> PathBuf {
        let mut full = self.root.clone();
        full.extend(path.split('/'));
        full
    }

    /// The next free path for `name` in `folder`, and its key in `names`.
    fn free(&mut self, folder: &str, name: &str) -> (String, String) {
        let all = storage_key(&within(folder, name), u32::MAX);
        let n = self.next.entry(all).or_insert(1);
        loop {
            let path = within(folder, &numbered(name, *n));
            let key = storage_key(&path, u32::MAX);
            if !self.names.contains_key(&key) {
                return (path, key);
            }
            *n += 1;
        }
    }

    /// Makes a file or a folder called `name` in `folder` with `make`, and gives its path. No
    /// drive takes every name: macOS refuses characters that it does not know, and eCryptfs long
    /// names. Such a name gets plain characters, and fewer of them. If the drive refuses that,
    /// too, whatever its reason, phonehop makes a name up.
    fn make<T>(
        &mut self,
        folder: &str,
        name: &str,
        is_folder: bool,
        make: impl Fn(&Path) -> Result<T>,
    ) -> Result<(String, T)> {
        let (path, key) = self.free(folder, name);
        let mut refused = match make(&self.on_disk(&path)) {
            Ok(made) => {
                self.names.insert(key, (path.clone(), is_folder));
                return Ok((path, made));
            }
            Err(e) => e,
        };
        let mut tried = vec![name.to_string()];
        for other in [plain_name(name), made_up_name(name, is_folder)] {
            if !self.refused(&refused) {
                break;
            }
            if tried.contains(&other) {
                continue;
            }
            let (there, there_key) = self.free(folder, &other);
            match make(&self.on_disk(&there)) {
                Ok(made) => {
                    let new = there.rsplit('/').next().unwrap_or_default();
                    self.renamed.push(format!("{path} → {new}"));
                    self.names.insert(there_key, (there.clone(), is_folder));
                    // What comes next for the refused folder goes into the same one.
                    self.names.insert(key, (there.clone(), is_folder));
                    return Ok((there, made));
                }
                Err(e) => refused = e,
            }
            tried.push(other);
        }
        Err(refused)
    }

    /// The path of the folder `name` in `folder`. One that is there is used again.
    fn folder(&mut self, folder: &str, name: &str) -> Result<String> {
        let name = safe_name(name);
        let all = storage_key(&within(folder, &name), u32::MAX);
        if let Some(there) = self.folders.get(&all) {
            return Ok(there.clone());
        }
        let there = match self.numbered_folder(folder, &name) {
            Some(there) => there,
            None => {
                let make = |path: &Path| Ok(private::create_dir(path)?);
                self.make(folder, &name, true, make)?.0
            }
        };
        self.folders.insert(all, there.clone());
        Ok(there)
    }

    /// A file can have the name of a folder: then the folder has a number.
    fn numbered_folder(&self, folder: &str, name: &str) -> Option<String> {
        for n in 1.. {
            let key = storage_key(&within(folder, &numbered(name, n)), u32::MAX);
            if let (there, true) = self.names.get(&key)? {
                return Some(there.clone());
            }
        }
        None
    }

    /// Begins the file `wanted`, such as `Contacts/Phone.vcf`, and makes the folders it needs.
    pub fn begin(&mut self, wanted: &str) -> Result<OpenFile> {
        let mut folders: Vec<&str> = wanted.split('/').collect();
        let file = safe_name(folders.pop().unwrap_or_default());
        let mut folder = String::new();
        for name in folders {
            folder = self.folder(&folder, name)?;
        }
        let (path, out) = self.make(&folder, &file, false, AtomicFile::create)?;
        let out = BufWriter::new(out);
        Ok(OpenFile { out, path })
    }

    /// `date`: seconds since 1970; None: now. Gives the path of the file in the export.
    pub fn finish(&mut self, file: OpenFile, date: Option<u64>) -> Result<String> {
        let out = file.out.into_inner().map_err(|e| e.into_error())?;
        if !out.place(date)? {
            self.undated += 1;
        }
        let top = file.path.split('/').next().unwrap_or_default();
        self.filled.insert(top.into());
        Ok(file.path)
    }

    /// Writes a whole file.
    pub fn put(
        &mut self,
        wanted: &str,
        date: Option<u64>,
        content: &mut dyn Read,
    ) -> Result<String> {
        let mut file = self.begin(wanted)?;
        io::copy(content, &mut file)?;
        self.finish(file, date)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic_file::small_disk::SmallDisk;

    fn new() -> (tempfile::TempDir, ExportDir) {
        let tmp = tempfile::tempdir().unwrap();
        let out = ExportDir::create(tmp.path(), "x_export").unwrap();
        (tmp, out)
    }

    fn put(out: &mut ExportDir, wanted: &str, text: &str) -> String {
        out.put(wanted, None, &mut text.as_bytes()).unwrap()
    }

    #[test]
    fn names_are_safe_on_every_system() {
        for (raw, safe) in [
            ("IMG 1.jpg", "IMG 1.jpg"),
            ("Größe 👋.jpg", "Größe 👋.jpg"),
            ("a:b?.jpg", "a_b_.jpg"),
            ("a/b\\c", "a_b_c"),
            ("a\u{7}b", "a_b"),
            ("a\u{202e}gpj.exe", "a_gpj.exe"),
            ("Notes ", "Notes_"),
            ("Notes.", "Notes_"),
            ("", "_"),
            (".", "_"),
            ("..", "._"),
            (".nomedia", ".nomedia"),
            ("con", "_con"),
            ("NUL.txt", "_NUL.txt"),
            ("com1.log", "_com1.log"),
            ("COM", "COM"),
            ("console.log", "console.log"),
            // Files are written under such a name first.
            ("a.jpg.partial", "a.jpg.partial_"),
            ("a.PARTIAL", "a.PARTIAL_"),
        ] {
            assert_eq!(safe_name(raw), safe, "{raw:?}");
            assert_eq!(safe_name(safe), safe, "twice: {raw:?}");
        }
    }

    #[test]
    fn a_long_name_is_cut_and_keeps_its_ending() {
        let safe = safe_name(&format!("{}.jpeg", "ä".repeat(300)));
        assert!(safe.len() <= LONGEST && safe.ends_with("ä.jpeg"), "{safe}");
        assert!(safe_name(&"x".repeat(300)).len() <= LONGEST);
    }

    /// Windows and macOS take `A.jpg` and `a.jpg` for one name.
    #[test]
    fn a_taken_name_gets_a_number_and_nothing_is_written_over() {
        let (_tmp, mut out) = new();
        assert_eq!(put(&mut out, "Photos/a.jpg", "1"), "Photos/a.jpg");
        assert_eq!(put(&mut out, "photos/A.jpg", "2"), "Photos/A (2).jpg");
        assert_eq!(put(&mut out, "Photos/a.jpg", "3"), "Photos/a (3).jpg");
        assert_eq!(put(&mut out, "Photos/a.jpg/b", "4"), "Photos/a (4).jpg/b");
        // The rest of that folder goes with it.
        assert_eq!(put(&mut out, "Photos/a.jpg/c", "5"), "Photos/a (4).jpg/c");
        let read = |name: &str| std::fs::read_to_string(out.root().join(name)).unwrap();
        assert_eq!(read("Photos/a.jpg"), "1");
        assert_eq!(read("Photos/A (2).jpg"), "2");
    }

    /// Names can come from anyone: a crafted backup has any number of calendars with one name.
    #[test]
    fn many_files_with_one_name_are_named_soon() {
        const ALL: usize = 8000;
        let (_tmp, mut out) = new();
        let started = std::time::Instant::now();
        let mut names = Vec::new();
        for i in 0..=ALL {
            let wanted = match i {
                0 => "c (3).ics",
                i => ["c.ics", "C.ics"][i % 2],
            };
            let made = out.make("", wanted, false, |_| Ok(()));
            names.push(made.unwrap().0);
        }
        let first = ["c (3).ics", "C.ics", "c (2).ics", "C (4).ics", "c (5).ics"];
        assert_eq!(names[..5], first);
        // Each file of a folder asks for the folder, too.
        for _ in 0..ALL {
            assert_eq!(out.folder("", "c.ics").unwrap(), "c (8002).ics");
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn a_file_named_like_an_unfinished_one_is_not_lost() {
        let (_tmp, mut out) = new();
        let first = put(&mut out, "a.jpg.partial", "1");
        put(&mut out, "a.jpg", "2");
        let text = std::fs::read_to_string(out.root().join(first)).unwrap();
        assert_eq!(text, "1");
    }

    #[test]
    fn a_file_keeps_its_date() {
        let (_tmp, mut out) = new();
        let path = out
            .put("a.jpg", Some(1_600_000_000), &mut &b"x"[..])
            .unwrap();
        let meta = std::fs::metadata(out.root().join(path)).unwrap();
        let date = meta.modified().unwrap();
        let secs = date
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!((secs, out.undated()), (1_600_000_000, 0));
    }

    #[test]
    fn a_second_export_is_a_second_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let name = |_: u32| {
            let out = ExportDir::create(tmp.path(), "x_export").unwrap();
            out.root()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        };
        assert_eq!([1, 2].map(name), ["x_export", "x_export-2"]);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_open_it() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, mut out) = new();
        put(&mut out, "Contacts/Phone.vcf", "x");
        let mode = |path: &str| {
            let meta = std::fs::metadata(out.root().join(path)).unwrap();
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode(""), 0o700);
        assert_eq!(mode("Contacts"), 0o700);
        assert_eq!(mode("Contacts/Phone.vcf"), 0o600);
    }

    /// eCryptfs takes names of up to 143 bytes, and a long name of plain letters gets no shorter
    /// as plain letters.
    #[test]
    fn a_plain_name_that_the_drive_refuses_is_made_shorter() {
        let (_tmp, mut out) = new();
        let _disk = SmallDisk::with_longest_name(out.root(), 143);
        let (x, y) = ("x".repeat(180), "y".repeat(150));
        let (short_x, short_y) = ("x".repeat(96), "y".repeat(100));
        let first = put(&mut out, &format!("Files/{x}.pdf"), "1");
        let second = put(&mut out, &format!("Files/{x}.pdf"), "2");
        assert_eq!(first, format!("Files/{short_x}.pdf"));
        assert_eq!(second, format!("Files/{short_x} (2).pdf"));
        // A folder, and what comes next for it goes into the same one.
        let a = put(&mut out, &format!("Files/{y}/a.txt"), "a");
        let b = put(&mut out, &format!("Files/{y}/b.txt"), "b");
        assert_eq!(
            [a, b],
            [0, 1].map(|n| format!("Files/{short_y}/{}.txt", ["a", "b"][n]))
        );
        let read = |name: &str| std::fs::read_to_string(out.root().join(name)).unwrap();
        assert_eq!(read(&first), "1");
        assert_eq!(read(&second), "2");
        assert_eq!(
            out.renamed(),
            [
                format!("Files/{x}.pdf → {short_x}.pdf"),
                format!("Files/{x} (2).pdf → {short_x} (2).pdf"),
                format!("Files/{y} → {short_y}"),
            ]
        );
    }

    /// A drive can refuse a short and plain name, too. Then phonehop makes one up.
    #[test]
    fn a_plain_name_that_the_drive_refuses_gets_a_made_up_one() {
        let (_tmp, mut out) = new();
        let _disk = SmallDisk::with_refused_name(out.root(), "b");
        assert_eq!(put(&mut out, "Files/b.txt", "1"), "Files/file.txt");
        assert_eq!(put(&mut out, "Files/bä.txt", "2"), "Files/file (2).txt");
        assert_eq!(put(&mut out, "Files/b/a.txt", "3"), "Files/folder/a.txt");
        assert_eq!(put(&mut out, "Files/b/c.txt", "4"), "Files/folder/c.txt");
        assert_eq!(
            put(&mut out, "Files/file.txt", "5"),
            "Files/file (3).txt",
            "nothing is written over"
        );
        assert_eq!(
            out.renamed(),
            [
                "Files/b.txt → file.txt",
                "Files/bä.txt → file (2).txt",
                "Files/b → folder",
            ]
        );
    }

    /// An ending that is not plain can be what the drive refuses: a made-up name goes without.
    #[test]
    fn a_made_up_name_has_a_plain_ending_or_none() {
        let (_tmp, mut out) = new();
        let _disk = SmallDisk::with_refused_name(out.root(), "x");
        assert_eq!(put(&mut out, "Files/x.jpg", "1"), "Files/file.jpg");
        assert_eq!(put(&mut out, "Files/x.j?g", "2"), "Files/file");
    }

    /// Another name helps only when the drive refuses this one. A full drive is asked once.
    #[test]
    fn another_name_is_tried_only_for_a_refused_one() {
        let (_tmp, mut out) = new();
        for (kind, tries) in [
            (io::ErrorKind::StorageFull, 1),
            (io::ErrorKind::InvalidFilename, 3),
        ] {
            let tried = std::cell::RefCell::new(Vec::new());
            let make = |path: &Path| -> Result<()> {
                tried.borrow_mut().push(path.to_path_buf());
                Err(io::Error::from(kind).into())
            };
            assert!(out.make("", "ä.txt", false, make).is_err());
            assert_eq!(tried.borrow().len(), tries, "{kind:?}: {tried:?}");
        }
    }

    /// One that takes no name with this ending takes no name for the file, and that costs only
    /// this file.
    #[test]
    fn a_file_that_the_drive_takes_under_no_name_stays_refused() {
        let (_tmp, mut out) = new();
        let _disk = SmallDisk::with_refused_name(out.root(), "b");
        assert!(out.begin("Files/a.pub").is_err());
        assert!(out.begin("Files/file.pub").is_err());
        assert_eq!(put(&mut out, "Files/a.txt", "a"), "Files/a.txt");
        assert!(out.renamed().is_empty());
    }

    /// The same error for one file only, as from a virus scanner that holds it, is no drive that
    /// turned read-only.
    #[cfg(unix)]
    #[test]
    fn a_file_without_permission_costs_only_itself() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, mut out) = new();
        put(&mut out, "Files/locked/a.txt", "a");
        let locked = out.root().join("Files/locked");
        let mode = |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode));
        mode(0o500).unwrap();
        let result = out.begin("Files/locked/b.txt").map(|_| ());
        mode(0o700).unwrap();
        let Err(e) = result else {
            return; // root writes everywhere
        };
        assert!(matches!(&e, Error::Io(e) if e.kind() == io::ErrorKind::PermissionDenied));
        assert!(out.refused(&e), "{e}");
        let left = std::fs::read_dir(out.root()).unwrap().count();
        assert_eq!(left, 1, "only `Files`");
    }

    #[test]
    fn a_file_that_is_not_finished_goes_away() {
        let (_tmp, mut out) = new();
        drop(out.begin("a.vcf").unwrap());
        assert_eq!(std::fs::read_dir(out.root()).unwrap().count(), 0);
    }
}
