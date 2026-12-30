//! Names that a phone's shared storage refuses for new files, and the ones they get instead.

use crate::checksum::sha256;
use crate::export_dir::{safe_name, split_ending};

/// From Android 11 on, Android's media storage makes the new files. It refuses a path with one
/// of these characters in it, also in the name of a folder ("Operation not permitted"). What is
/// there from an older Android stays, and can be read.
const REFUSES_FROM: u32 = 30;

fn is_refused(path: &str) -> bool {
    path.contains(|c: char| c.is_ascii_control() || "\"*:<>?\\|".contains(c))
}

/// `10:30.jpg` is `10_30-3F2A91C0.jpg`: the name that an export gives it for a drive that
/// refuses the old one, and eight letters made from the old one. So it does not depend on which
/// other files there are: it is the same in every run and from every backup, and no two files
/// (`10:30.jpg`, `10?30.jpg`, `10_30.jpg`) meet.
fn changed(name: &str) -> String {
    let safe = safe_name(name);
    let (stem, ending) = split_ending(&safe);
    let mark = sha256(name.as_bytes())[..8].to_uppercase();
    format!("{stem}-{mark}{ending}")
}

/// Where a phone of this version gets a new file or folder instead; None when it takes `path`.
pub fn new_path(path: &str, sdk: u32) -> Option<String> {
    if sdk < REFUSES_FROM || !is_refused(path) {
        return None;
    }
    let names = path.split('/').map(|name| match is_refused(name) {
        true => changed(name),
        false => name.to_string(),
    });
    Some(names.collect::<Vec<_>>().join("/"))
}

/// The folders of `old`, and itself, that have a new name of their own in `new` (see
/// `new_path`): each with its path there.
pub fn changes<'a>(old: &'a str, new: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let ends = |path: &'a str| {
        let folders = path.match_indices('/').map(|(i, _)| i);
        folders.chain([path.len()]).map(|end| &path[..end])
    };
    let last = |path: &'a str| path.rsplit('/').next();
    ends(old)
        .zip(ends(new))
        .filter(move |(old, new)| last(old) != last(new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_android_11_and_later_refuse_a_name() {
        for name in [
            "a:b", "a?b", "a\"b", "a*b", "a<b", "a>b", "a|b", "a\\b", "a\nb", "a\u{7f}b",
        ] {
            let path = format!("DCIM/{name}.jpg");
            assert_eq!(new_path(&path, 28), None, "{name:?}");
            assert_eq!(new_path(&path, 29), None, "{name:?}");
            for sdk in [30, 37] {
                let new = new_path(&path, sdk).unwrap();
                assert!(
                    new.starts_with("DCIM/a_b-") && new.ends_with(".jpg"),
                    "{new}"
                );
                assert_eq!(new_path(&new, sdk), None, "{new}");
            }
        }
        // They take all of these.
        for name in [
            " a.jpg ",
            "a.",
            "a\u{85}b",
            "aux",
            "a.partial",
            "\u{202e}gpj.a",
            "é",
            "'$&;",
        ] {
            assert_eq!(new_path(name, 37), None, "{name:?}");
        }
    }

    #[test]
    fn only_the_names_that_are_refused_are_changed() {
        let new = new_path("Trip: Rome/ day 1./a?.jpg", 34).unwrap();
        let [folder, day, file] = new.split('/').collect::<Vec<_>>()[..] else {
            panic!("{new}");
        };
        assert!(folder.starts_with("Trip_ Rome-"), "{folder}");
        assert_eq!(day, " day 1.");
        assert!(file.starts_with("a_-") && file.ends_with(".jpg"), "{file}");
        let told: Vec<_> = changes("Trip: Rome/ day 1./a?.jpg", &new).collect();
        assert_eq!(
            told,
            [
                ("Trip: Rome", folder),
                ("Trip: Rome/ day 1./a?.jpg", new.as_str())
            ]
        );
    }

    /// The name must never change: the next run would not find the file, and send it again.
    #[test]
    fn a_name_is_the_same_for_ever() {
        assert_eq!(new_path("10:30.jpg", 34).unwrap(), "10_30-C53EB117.jpg");
    }

    #[test]
    fn a_long_name_still_fits_and_stays_its_own() {
        let long = |end: &str| format!("{}:{end}.jpg", "é".repeat(120));
        let new = [long("1"), long("2")].map(|name| new_path(&name, 34).unwrap());
        assert!(
            new.iter()
                .all(|name| name.len() <= 255 && name.ends_with(".jpg"))
        );
        assert_ne!(new[0], new[1]);
    }
}
