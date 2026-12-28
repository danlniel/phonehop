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
    let mut name = shortened(&clean);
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

/// `("a", ".jpg")`. A name without an ending has an empty one.
fn split_ending(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= LONGEST_ENDING => name.split_at(at),
        _ => (name, ""),
    }
}

fn shortened(name: &str) -> String {
    if name.len() <= LONGEST {
        return name.into();
    }
    let (stem, ending) = split_ending(name);
    let mut end = LONGEST - ending.len();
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

pub struct ExportDir {
    root: PathBuf,
    /// What is in it, by how the loosest drive compares names: the path it got, and whether it
    /// is a folder.
    names: HashMap<String, (String, bool)>,
    /// `Photos`, `Calls.html`: what lies directly in it and has at least one whole file.
    filled: HashSet<String>,
    undated: u64,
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
                        filled: HashSet::new(),
                        undated: 0,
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

    /// Name by name: Windows does not take `/` in every kind of path.
    fn on_disk(&self, path: &str) -> PathBuf {
        let mut full = self.root.clone();
        full.extend(path.split('/'));
        full
    }

    /// The path in `folder` that `wanted` gets. A folder that is there is used again; a file
    /// gets the next free number.
    fn name(&mut self, folder: &str, wanted: &str, is_folder: bool) -> Result<String> {
        let wanted = safe_name(wanted);
        let mut n = 1;
        loop {
            let name = numbered(&wanted, n);
            let path = match folder {
                "" => name,
                folder => format!("{folder}/{name}"),
            };
            let key = storage_key(&path, u32::MAX);
            match self.names.get(&key) {
                Some((there, true)) if is_folder => return Ok(there.clone()),
                Some(_) => n += 1,
                None => {
                    if is_folder {
                        private::create_dir(&self.on_disk(&path))?;
                    }
                    self.names.insert(key, (path.clone(), is_folder));
                    return Ok(path);
                }
            }
        }
    }

    /// Begins the file `wanted`, such as `Contacts/Phone.vcf`, and makes the folders it needs.
    pub fn begin(&mut self, wanted: &str) -> Result<OpenFile> {
        let mut folders: Vec<&str> = wanted.split('/').collect();
        let file = folders.pop().unwrap_or_default();
        let mut folder = String::new();
        for name in folders {
            folder = self.name(&folder, name, true)?;
        }
        let path = self.name(&folder, file, false)?;
        let out = BufWriter::new(AtomicFile::create(&self.on_disk(&path))?);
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
        let read = |name: &str| std::fs::read_to_string(out.root().join(name)).unwrap();
        assert_eq!(read("Photos/a.jpg"), "1");
        assert_eq!(read("Photos/A (2).jpg"), "2");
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

    #[test]
    fn a_file_that_is_not_finished_goes_away() {
        let (_tmp, mut out) = new();
        drop(out.begin("a.vcf").unwrap());
        assert_eq!(std::fs::read_dir(out.root()).unwrap().count(), 0);
    }
}
