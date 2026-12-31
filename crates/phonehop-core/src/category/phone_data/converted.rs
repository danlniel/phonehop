//! What the converters of other programs' backups share.

use crate::export_dir::shortened;

/// How many of one kind a converter will write.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub all: u64,
    /// Of messages: how many become an MMS, and the size of their files.
    pub pictures: Option<u64>,
    pub bytes: u64,
}

/// Android puts some 20 letters of its own before the name of a file, and takes 255 bytes.
const MOST_IN_A_NAME: usize = 200;

/// What does not go to the phone, for people to read.
pub fn left_out(n: u64, one_and_many: [&str; 2], why: &str) -> Option<String> {
    note(n, one_and_many, why).map(|n| format!("left out: {n}"))
}

/// "3 contacts were …": only when there are any.
pub fn note(n: u64, one_and_many: [&str; 2], what: &str) -> Option<String> {
    let [one, many] = one_and_many;
    (n > 0).then(|| format!("{n} {} {what}", if n == 1 { one } else { many }))
}

/// A name without folders: Android, and an app on the phone, may save the file under it.
pub fn plain_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let kept: String = last.chars().filter(|c| !c.is_control()).collect();
    shortened(&kept, MOST_IN_A_NAME).trim_matches('.').into()
}
