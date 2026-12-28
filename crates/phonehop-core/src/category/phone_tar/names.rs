//! The names of the phone's files as a backup stores them. There they are valid text, and on
//! the phone they can be any bytes.

use std::char::REPLACEMENT_CHARACTER;
use std::collections::{HashMap, HashSet};

use unicode_normalization::UnicodeNormalization;

use crate::device::storage::storage_key;
use crate::model::source::Source;

/// Bytes that are no text are shown as `\xe4`.
pub(super) fn escaped(name: &[u8]) -> String {
    let mut shown = String::new();
    for chunk in name.utf8_chunks() {
        shown.push_str(chunk.valid());
        for byte in chunk.invalid() {
            shown.push_str(&format!("\\x{byte:02x}"));
        }
    }
    shown
}

/// Names the first of them.
pub fn name_some(names: &[String]) -> String {
    const NAMED: usize = 5;
    let mut some = names[..names.len().min(NAMED)].join(", ");
    if names.len() > NAMED {
        some.push_str(&format!(" and {} more", names.len() - NAMED));
    }
    some
}

/// Why `path` cannot be restored next to `other`: this phone takes both for one name. Two
/// names that look the same on a screen would read like a mistake, so it says what differs.
pub fn same_name_as(path: &str, other: &str) -> String {
    let what_differs = if path.nfd().eq(other.nfd()) {
        ", with its accents written another way"
    } else {
        ""
    };
    format!("for this phone its name is the same as {other}{what_differs}")
}

/// Gives each file and folder of one archive the path it has in the backup.
pub struct StoredNames {
    /// What a warning shows before each path.
    prefix: String,
    /// What the names are stored for: a backup, or a move.
    source: Source,
    /// `A` and `a` are the same name there.
    ignores_case: bool,
    folders: HashMap<Vec<u8>, String>,
    taken: HashSet<String>,
}

impl StoredNames {
    pub fn new(prefix: &str, ignores_case: bool, source: Source) -> Self {
        StoredNames {
            prefix: prefix.into(),
            source,
            ignores_case,
            folders: HashMap::new(),
            taken: HashSet::new(),
        }
    }

    /// The stored form of `path`, which is `rel` with a � for every byte that is no text. Two
    /// names can look the same then, and one can be too long for Android.
    pub fn store(
        &mut self,
        path: &[u8],
        rel: &str,
        is_folder: bool,
        warnings: &mut Vec<String>,
    ) -> String {
        if !rel.contains(REPLACEMENT_CHARACTER) {
            return rel.to_string(); // nearly always; every changed name has one
        }
        let path = path.strip_prefix(b"./").unwrap_or(path);
        let path = path.strip_suffix(b"/").unwrap_or(path);
        self.store_changed(path, is_folder, warnings)
    }

    fn store_changed(
        &mut self,
        path: &[u8],
        is_folder: bool,
        warnings: &mut Vec<String>,
    ) -> String {
        if let Some(stored) = self.folders.get(path) {
            return stored.clone();
        }
        let shown = String::from_utf8_lossy(path);
        if !shown.contains(REPLACEMENT_CHARACTER) {
            return shown.to_string();
        }
        let (above, name) = match path.iter().rposition(|b| *b == b'/') {
            Some(slash) => {
                let above = self.store_changed(&path[..slash], true, warnings);
                (above + "/", &path[slash + 1..])
            }
            None => (String::new(), path),
        };
        let as_text = String::from_utf8_lossy(name);
        let is_text = std::str::from_utf8(name).is_ok();
        let mut stored = if is_text {
            format!("{above}{name}", name = as_text)
        } else {
            format!("{above}{}", fitted(&as_text, ""))
        };
        if as_text.contains(REPLACEMENT_CHARACTER) {
            let mut number = 1;
            while !self.take(&stored) {
                number += 1;
                stored = format!("{above}{}", fitted(&as_text, &format!(" ({number})")));
            }
            let (taken, writes) = match self.source {
                Source::Backup => (
                    "its name is taken in this backup",
                    "a restore will write it",
                ),
                Source::OldPhone => ("its name is taken in this move", "the move writes it"),
            };
            let why = match (is_text, number) {
                (false, _) => Some("its name is not valid text"),
                (true, 1) => None,
                (true, _) => Some(taken),
            };
            warnings.extend(why.map(|why| {
                format!(
                    "{0}{1}: {why}, so {writes} as {0}{stored}",
                    self.prefix,
                    escaped(path)
                )
            }));
        }
        if is_folder {
            self.folders.insert(path.to_vec(), stored.clone());
        }
        stored
    }

    /// False when something else has this path already.
    fn take(&mut self, path: &str) -> bool {
        self.taken.insert(if self.ignores_case {
            // The phone it will be restored to may be any.
            storage_key(path, u32::MAX)
        } else {
            path.to_string()
        })
    }
}

/// `name` with `number` before its extension. When that is too long, a � stands for the end
/// of what comes before.
fn fitted(name: &str, number: &str) -> String {
    /// Of Android, in bytes.
    const LONGEST_NAME: usize = 255;
    const LONGEST_EXTENSION: usize = 16;
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= LONGEST_EXTENSION => name.split_at(dot),
        _ => (name, ""),
    };
    let room = LONGEST_NAME - number.len() - extension.len();
    if stem.len() <= room {
        return format!("{stem}{number}{extension}");
    }
    let mut end = room - REPLACEMENT_CHARACTER.len_utf8();
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{REPLACEMENT_CHARACTER}{number}{extension}", &stem[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stores the paths in this order; a slash at the end marks a folder.
    fn stored(ignores_case: bool, paths: &[&[u8]]) -> (Vec<String>, Vec<String>) {
        let mut names = StoredNames::new("ce/", ignores_case, Source::Backup);
        let mut warnings = Vec::new();
        let all = paths.iter().map(|path| {
            let rel = String::from_utf8_lossy(path);
            let rel = rel.trim_end_matches('/');
            names.store(path, rel, path.ends_with(b"/"), &mut warnings)
        });
        (all.collect(), warnings)
    }

    #[test]
    fn names_that_look_the_same_as_text_get_a_number() {
        let (paths, warnings) = stored(
            false,
            &[
                b"f/\xd6\xd0.jpg",
                b"f/\xca\xfd.jpg",
                b"f/a.jpg",
                b"f/\xc4\xe3.jpg",
                b"f/.\xd6",
                b"f/.\xd7",
            ],
        );
        assert_eq!(
            paths,
            [
                "f/��.jpg",
                "f/�� (2).jpg",
                "f/a.jpg",
                "f/�� (3).jpg",
                "f/.�",
                "f/.� (2)"
            ]
        );
        assert_eq!(warnings.len(), 5, "{warnings:?}");
        assert_eq!(
            warnings[1],
            "ce/f/\\xca\\xfd.jpg: its name is not valid text, so a restore will write it as ce/f/�� (2).jpg"
        );
    }

    /// While a move reads the old phone, the same names are said for the move.
    #[test]
    fn in_a_move_a_changed_name_is_said_for_the_move() {
        let mut names = StoredNames::new("ce/", false, Source::OldPhone);
        let mut warnings = Vec::new();
        for path in [&b"f/\xc4.jpg"[..], b"f/\xc5.jpg"] {
            let rel = String::from_utf8_lossy(path).to_string();
            names.store(path, &rel, false, &mut warnings);
        }
        assert_eq!(
            warnings,
            [
                "ce/f/\\xc4.jpg: its name is not valid text, so the move writes it as ce/f/\u{fffd}.jpg",
                "ce/f/\\xc5.jpg: its name is not valid text, so the move writes it as ce/f/\u{fffd} (2).jpg"
            ]
        );
        let mut names = StoredNames::new("", false, Source::OldPhone);
        let mut warnings = Vec::new();
        names.store("x\u{fffd}".as_bytes(), "x\u{fffd}", false, &mut warnings);
        names.store("x\u{fffd}".as_bytes(), "x\u{fffd}", false, &mut warnings);
        assert_eq!(
            warnings,
            ["x\u{fffd}: its name is taken in this move, so the move writes it as x\u{fffd} (2)"]
        );
    }

    /// Its files go along, so they stay apart from those of the other one.
    #[test]
    fn a_folder_that_gets_another_name_takes_its_files_along() {
        let (paths, warnings) = stored(
            false,
            &[
                b"\xd6/",
                b"\xd6/a",
                b"\xd6/x/",
                b"\xd6/x/a",
                b"\xca/",
                b"\xca/a",
                b"\xca/x/",
                b"\xca/x/a",
                b"\xca/\xd6",
            ],
        );
        assert_eq!(
            paths,
            [
                "�",
                "�/a",
                "�/x",
                "�/x/a",
                "� (2)",
                "� (2)/a",
                "� (2)/x",
                "� (2)/x/a",
                "� (2)/�"
            ]
        );
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        // Also when the rules left out the entry of the folder itself.
        let (paths, warnings) = stored(false, &[b"\xd6/a", b"\xd6/b", b"\xca/a", b"\xca/b"]);
        assert_eq!(paths, ["�/a", "�/b", "� (2)/a", "� (2)/b"]);
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    #[test]
    fn a_name_that_grows_too_long_is_shortened() {
        let mut long = vec![0xd6; 90];
        long.extend_from_slice(b".jpg");
        // The last byte is the only one that is no text.
        let mut at_the_end = vec![b'a'; 254];
        at_the_end.push(0xd6);
        let umlauts = ["ü".repeat(126).as_bytes(), b"\xd6"].concat();
        // What comes after this dot is no extension.
        let dot = [b"a.", &long[..90]].concat();
        let (paths, warnings) = stored(false, &[&long, &long[1..], &at_the_end, &umlauts, &dot]);
        assert_eq!(paths[0], format!("{}.jpg", "�".repeat(83)));
        assert_eq!(paths[1], format!("{} (2).jpg", "�".repeat(82)));
        assert_eq!(paths[2], format!("{}�", "a".repeat(252)));
        assert_eq!(paths[3], format!("{}�", "ü".repeat(126)));
        assert_eq!(paths[4], format!("a.{}", "�".repeat(84)));
        for (path, warning) in paths.iter().zip(&warnings) {
            assert!(path.len() <= 255, "{path}");
            assert!(warning.ends_with(&format!(" as ce/{path}")), "{warning}");
        }
    }

    #[test]
    fn five_names_are_enough() {
        let names: Vec<String> = (1..=7).map(|i| i.to_string()).collect();
        assert_eq!(name_some(&names[..5]), "1, 2, 3, 4, 5");
        assert_eq!(name_some(&names), "1, 2, 3, 4, 5 and 2 more");
    }

    /// Somebody else's program can have put the � into it.
    #[test]
    fn a_valid_name_is_changed_only_when_it_is_taken() {
        let (paths, warnings) = stored(false, &["�".as_bytes(), b"\xd6"]);
        assert_eq!(paths, ["�", "� (2)"]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let (paths, warnings) = stored(false, &[b"\xd6", "�/".as_bytes(), "�/a".as_bytes()]);
        assert_eq!(paths, ["�", "� (2)", "� (2)/a"]);
        assert_eq!(
            warnings[1..],
            ["ce/�: its name is taken in this backup, so a restore will write it as ce/� (2)"]
        );
    }

    #[test]
    fn upper_and_lower_case_are_one_name_only_in_shared_storage() {
        for (ignores_case, second) in [(true, "�A (2)"), (false, "�A")] {
            let (paths, _) = stored(ignores_case, &[b"\xd6a", b"\xcaA"]);
            assert_eq!(paths, ["�a", second]);
        }
    }

    /// A phone keeps them apart, because such a name is no text to it. As text they are one
    /// name on the phone they are restored to.
    #[test]
    fn an_accent_written_in_two_ways_is_one_name_only_in_shared_storage() {
        for (ignores_case, second) in [(true, "e\u{301}� (2)"), (false, "e\u{301}�")] {
            let (paths, _) = stored(ignores_case, &[b"\xc3\xa9\xd6", b"e\xcc\x81\xd6"]);
            assert_eq!(paths, ["\u{e9}�", second]);
        }
    }
}
